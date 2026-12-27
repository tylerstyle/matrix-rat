//! Drawing the room popups: "New chat or room" (join, direct chat, create, invite) and
//! "Room info" with its member list. Also the two small ways in for the mouse.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::hit::{HitId, InputTarget};
use super::image::{Avatar, avatar_tile, draw_avatar};
use super::modal::{button, centered, field, popup, register_popup_escape, row};
use crate::action::Action;
use crate::app::App;
use crate::app::question::About;
use crate::manage::{
    BanPrompt, BrowseTarget, Click, Confirm, InfoPopup, InfoRow, NewPopup, OnTop, PermAction,
    RoleChooser, RoomSetting, SettingSubview, SpaceChoice, Stage, UNKNOWN_SPACE, address_entries,
    confirm_keys, enter_or_tap, notify_label, validate_permissions_draft,
};
use crate::matrix::{
    PreviewMembership, RoomAllow, RoomGuestAccess, RoomHistory, RoomJoinRule, RoomKnockRequest,
    RoomMember, RoomRetention, SpaceChild,
};
use crate::rowguard::{CHOOSE_ANOTHER, RowGuard};
use crate::scroll::{self, Drawn, Stay};
use crate::text::{sanitize_line, truncate, width, wrap, wrap_at_spaces};
use crate::theme::{Role, Theme};

const USER_SEARCH_MAX_ROWS: usize = 5;
/// Under the people found, where the server has more of them. With its indent it fits
/// the window on a phone of 36 columns.
const MORE_PEOPLE: &str = "More people match: type more";
/// The width of `[x] `, under whose label the line about the switch starts.
const SHARE_INDENT: usize = 4;

/// The `+` at the right end of the room list's title: new chat or room.
pub fn new_button(frame: &mut Frame, app: &mut App, area: Rect) {
    // The title (" 1 Rooms ") keeps its place; the button only where both fit.
    if area.width < 16 || area.height == 0 {
        return;
    }
    let rect = Rect::new(area.right() - 4, area.y, 3, 1);
    let action = Action::NewRoom;
    frame.render_widget(
        Line::from(Span::styled(" + ", app.theme.style(Role::StatusKey))),
        rect,
    );
    app.hits.add(rect, HitId::Do(action));
}

/// Makes the room's name in the title of the messages pane open the room info: that
/// room's, whichever pane has the focus.
pub fn title_hit(hits: &mut super::hit::HitMap, area: Rect, title: &str) {
    // " 2 " before the name, one space after it, inside the corner.
    let shown = (width(title) as u16 + 4).min(area.width.saturating_sub(2));
    hits.add(
        Rect::new(area.x + 1, area.y, shown, 1),
        hit(Click::OpenInfo),
    );
}

/// `text` cut or padded to exactly `columns` on screen.
pub(super) fn fit(text: &str, columns: usize) -> String {
    let mut out = truncate(text, columns);
    let used = width(&out);
    out.extend(std::iter::repeat_n(' ', columns.saturating_sub(used)));
    out
}

fn hit(click: Click) -> HitId {
    HitId::Do(Action::Manage(click))
}

// ----- new chat or room --------------------------------------------------------------

pub fn draw_new(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    match form.stage {
        Stage::Choose => chooser(frame, app, area, form),
        Stage::Create | Stage::CreateSpace => create(frame, app, area, form),
        Stage::Browse => browse(frame, app, area, form),
        Stage::Preview => preview(frame, app, area, form),
        Stage::Direct | Stage::Invite => one_field(frame, app, area, form),
    }
}

fn chooser(frame: &mut Frame, app: &mut App, area: Rect, form: &NewPopup) {
    let count = Stage::CHOICES.len();
    let est_room = 58u16
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(10) as usize;
    let content_rows: usize = Stage::CHOICES
        .iter()
        .enumerate()
        .map(|(n, stage)| {
            let num_prefix = format!("  {} ", n + 1);
            super::wrap_choice(&num_prefix, stage.title(), est_room).len()
                + super::wrap_choice("    ", stage.summary(), est_room).len()
        })
        .sum();
    // Leave a blank row between choices when there is room (matching the wide 3-row pitch),
    // otherwise pack tightly without cutting any choice text.
    let spaced = content_rows + count.saturating_sub(1);
    let desired_h = (spaced + 4) as u16;
    let Some(rect) = centered(area, 58, desired_h) else {
        return;
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        Stage::Choose.title(),
        "↑↓ select · Enter · Esc close",
    );
    let theme = app.theme.clone();
    let room = inner.width as usize;
    struct ChoiceItem {
        stage: Stage,
        idx: usize,
        title: Vec<(String, String)>,
        summary: Vec<(String, String)>,
    }
    let mut items: Vec<ChoiceItem> = Stage::CHOICES
        .into_iter()
        .enumerate()
        .map(|(n, stage)| {
            let marker = if form.choice == n { "› " } else { "  " };
            let title = super::wrap_choice(&format!("{marker}{} ", n + 1), stage.title(), room);
            let summary = super::wrap_choice("    ", stage.summary(), room);
            ChoiceItem {
                stage,
                idx: n,
                title,
                summary,
            }
        })
        .collect();
    let total_lines: usize = items
        .iter()
        .map(|item| item.title.len() + item.summary.len())
        .sum();
    let avail = inner.height as usize;
    let one_line_choice = |prefix: &str, text: &str| -> Vec<(String, String)> {
        let max = room.saturating_sub(width(prefix)).max(1);
        vec![(prefix.to_owned(), fit(text, max))]
    };
    // When all wrapped rows do not fit vertically (e.g. 36x12), fall back to one line
    // each with `…` so every choice — especially the selected one — stays visible; if
    // extra rows remain, let the selected choice wrap its summary.
    if total_lines > avail {
        let selected_idx = form.choice.min(count.saturating_sub(1));
        if count * 2 <= avail {
            let mut extra = avail - count * 2;
            for item in &mut items {
                let marker = if item.idx == selected_idx {
                    "› "
                } else {
                    "  "
                };
                let title_prefix = format!("{marker}{} ", item.idx + 1);
                if item.title.len() > 1 {
                    item.title = one_line_choice(&title_prefix, item.stage.title());
                }
                if item.idx == selected_idx {
                    let allowed = 1 + extra;
                    if item.summary.len() <= allowed {
                        extra = extra.saturating_sub(item.summary.len().saturating_sub(1));
                    } else if allowed == 1 {
                        item.summary = one_line_choice("    ", item.stage.summary());
                    } else {
                        item.summary.truncate(allowed);
                        if let Some((prefix, last)) = item.summary.last_mut() {
                            let max = room.saturating_sub(width(prefix)).max(1);
                            *last = fit(&format!("{last}…"), max);
                        }
                        extra = 0;
                    }
                } else if item.summary.len() > 1 {
                    item.summary = one_line_choice("    ", item.stage.summary());
                }
            }
        } else {
            // Fewer than 2 rows per choice (e.g. 36x12 -> 9 inner rows for 5 choices):
            // keep every choice's title visible on 1 row and show the selected choice's
            // summary (wrapped if room, else truncated) in the remaining rows.
            let selected_summary_budget = avail.saturating_sub(count);
            for item in &mut items {
                let marker = if item.idx == selected_idx {
                    "› "
                } else {
                    "  "
                };
                let title_prefix = format!("{marker}{} ", item.idx + 1);
                item.title = one_line_choice(&title_prefix, item.stage.title());
                if item.idx == selected_idx && selected_summary_budget > 0 {
                    if item.summary.len() > selected_summary_budget {
                        if selected_summary_budget == 1 {
                            item.summary = one_line_choice("    ", item.stage.summary());
                        } else {
                            item.summary.truncate(selected_summary_budget);
                            if let Some((prefix, last)) = item.summary.last_mut() {
                                let max = room.saturating_sub(width(prefix)).max(1);
                                *last = fit(&format!("{last}…"), max);
                            }
                        }
                    }
                } else {
                    item.summary.clear();
                }
            }
        }
    }
    let total_lines: usize = items
        .iter()
        .map(|item| item.title.len() + item.summary.len())
        .sum();
    let gap = u16::from(total_lines + count <= avail);
    let mut y = u16::from(total_lines + count.saturating_sub(1) < avail);
    // If even 1 row per choice exceeds `avail` (e.g. phone 36x12 with key bar + composer),
    // scroll the window so the selected choice stays visible.
    let start = if total_lines > avail && avail > 0 {
        let selected_idx = form.choice.min(count.saturating_sub(1));
        (selected_idx + 1).saturating_sub(avail)
    } else {
        0
    };
    for ChoiceItem {
        stage,
        idx: n,
        title: title_lines,
        summary: summary_lines,
    } in items.into_iter().skip(start)
    {
        let selected = form.choice == n;
        let style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        let marker = if selected { "› " } else { "  " };
        let num = format!("{} ", n + 1);
        for (line_i, (prefix, part)) in title_lines.into_iter().enumerate() {
            if y >= inner.height {
                break;
            }
            let r = row(inner, y);
            let line = if line_i == 0 {
                Line::from(vec![
                    Span::styled(marker, theme.style(Role::TitleFocused)),
                    Span::styled(num.clone(), theme.style(Role::StatusKey)),
                    Span::styled(part, style),
                ])
            } else {
                Line::from(vec![Span::raw(prefix), Span::styled(part, style)])
            };
            crate::ui::draw_line(frame.buffer_mut(), r, &line);
            app.hits.add(r, hit(Click::Stage(stage)));
            y += 1;
        }
        for (prefix, part) in summary_lines {
            if y >= inner.height {
                break;
            }
            let r = row(inner, y);
            frame.render_widget(
                Line::from(Span::styled(
                    format!("{prefix}{part}"),
                    theme.style(Role::Muted),
                )),
                r,
            );
            app.hits.add(r, hit(Click::Stage(stage)));
            y += 1;
        }
        y = y.saturating_add(gap);
    }
}

/// Error, or what is being waited for.
fn message_text(form: &NewPopup) -> Option<(String, Role)> {
    match (&form.busy, &form.error) {
        (Some(busy), _) => Some(((*busy).to_owned(), Role::Muted)),
        (None, Some(error)) => Some((crate::text::sanitize(error), Role::Error)),
        (None, None) => None,
    }
}

/// [`message_text`] under a form.
fn message(frame: &mut Frame, theme: &Theme, form: &NewPopup, inner: Rect, top: u16) {
    let Some((text, role)) = message_text(form) else {
        return;
    };
    let top = top.min(inner.height);
    // Wrapped as it is counted, so that what counts as shown is what is shown.
    let lines = wrap(&text, usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>())
            .style(theme.style(role)),
        Rect::new(inner.x, inner.y + top, inner.width, inner.height - top),
    );
}

fn footer(form: &NewPopup) -> &'static str {
    if form.takes_message() {
        "Enter new line · Esc close"
    } else if form.busy.is_some() {
        "Esc close"
    } else if form.stage == Stage::Browse {
        if form.single {
            "↑↓ pick · Tab server · Enter preview · Esc close"
        } else {
            "↑↓ pick · Tab server · Enter preview · Esc back"
        }
    } else if form.stage == Stage::Preview {
        if form.single && !form.preview_from_browse {
            "Tab move · Enter confirm · Esc close"
        } else {
            "Tab move · Enter confirm · Esc back"
        }
    } else if form.share_offered() && form.focus == NewPopup::SHARE {
        if form.accepts() {
            "Space on/off · Enter accept · Esc close"
        } else {
            "Space on/off · Enter invite · Esc close"
        }
    } else if matches!(form.stage, Stage::Direct | Stage::Invite) && !form.user_results.is_empty() {
        if form.share_offered() {
            "↑↓ pick · Tab sharing · Enter · Esc close"
        } else if form.single {
            "↑↓ pick · Enter · Esc close"
        } else {
            "↑↓ pick · Enter · Esc back"
        }
    } else if form.share_offered() {
        if form.accepts() {
            "Tab to sharing · Enter accept · Esc close"
        } else {
            "Tab to sharing · Enter invite · Esc close"
        }
    } else if form.stage == Stage::Invite {
        if form.accepts() {
            "Enter accept · Esc close"
        } else {
            "Enter invite · Esc close"
        }
    } else if form.single {
        "Enter continue · Esc close"
    } else {
        "Enter continue · Esc back"
    }
}

/// What the last line of the window says once Esc was pressed with a message written, in
/// `room` columns: that the next one drops it. `touch`: the user taps, there or on Esc. (The
/// narrowest window there is has room for the short words.)
pub(super) fn drop_words(touch: bool, room: usize) -> &'static str {
    let (whole, short) = if touch {
        ("Tap again to drop your message", "Tap again drops")
    } else {
        ("Esc again drops your message", "Esc again drops")
    };
    if width(whole) <= room { whole } else { short }
}

/// [`popup`] for the window that takes a message. The question whether the message goes
/// stands where the way out stood, in the colour of the other questions, and is it still.
fn message_popup(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    rect: Rect,
    (title, keys): (&str, &str),
) -> Rect {
    if app.question() != Some(&About::Message) {
        return popup(frame, app, area, rect, title, keys);
    }
    app.question_is_shown();
    let words = drop_words(app.key_bar, usize::from(rect.width.saturating_sub(4)));
    let inner = popup(frame, app, area, rect, title, words);
    if app.hits.rect_of(HitId::PopupEscape).is_none() {
        // (Without the key's name in it, it is no way out to `popup`.)
        let line = format!(" {words} ");
        register_popup_escape(app, rect, &line, Some((0, width(&line))));
    }
    if let Some(at) = app.hits.rect_of(HitId::PopupEscape) {
        let style = app.theme.style(Role::Error).add_modifier(Modifier::BOLD);
        frame.buffer_mut().set_style(at, style);
    }
    inner
}

const DIRECT_HINT: &str =
    "Search by name or enter a user ID like @name:server. Any existing chat is opened.";
const MESSAGE_HINT: &str =
    "What you write goes into the chat's message box as it opens. Nothing is sent yet.";

/// The chat is being made: what is waited for, and under it the first message to them, which
/// can be written meanwhile. In the place of the form with the address, and as high.
fn starting_chat(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let inner_w = usize::from(
        66u16
            .min(area.width.saturating_sub(2))
            .saturating_sub(4)
            .max(1),
    );
    let lines = |text: &str| crate::text::wrap_at_spaces(text, inner_w);
    let hint = lines(MESSAGE_HINT);
    let slot = hint.len().max(lines(DIRECT_HINT).len()).max(2) + 1;
    let slot = u16::try_from(slot).unwrap_or(u16::MAX);
    let Some(rect) = centered(area, 66, slot.saturating_add(8)) else {
        return;
    };
    let words = (form.stage.title(), footer(form));
    let inner = message_popup(frame, app, area, rect, words);
    let theme = app.theme.clone();
    // On a low screen the explanation gives way first, then the empty row, whom the chat is
    // with, and what is waited for: the field is there as long as the window is.
    let hint_h = hint.len() as u16;
    let (hint_h, person) = if inner.height >= slot.saturating_add(4) {
        (hint_h, slot)
    } else if inner.height > hint_h.saturating_add(4) {
        (hint_h, hint_h + 1)
    } else {
        (0, 0)
    };
    let below = inner.height.saturating_sub(person);
    let message = person + below.saturating_sub(1).min(3);
    for (i, line) in hint.into_iter().take(usize::from(hint_h)).enumerate() {
        let line = Line::from(Span::styled(line, theme.style(Role::Muted)));
        frame.render_widget(line, row(inner, i as u16));
    }
    if below >= 3 {
        let at = row(inner, person);
        field(frame, &theme, at, "User ID", &mut form.user, false, false);
    }
    if below >= 2
        && let Some((text, role)) = message_text(form)
    {
        let line = Line::from(Span::styled(text, theme.style(role)));
        crate::ui::draw_line(frame.buffer_mut(), row(inner, message - 1), &line);
    }
    let target = InputTarget::NewField(NewPopup::MESSAGE);
    let at = row(inner, message);
    let (cursor, value_rect) = field(frame, &theme, at, "Message", &mut form.message, false, true);
    app.hits.add(at, HitId::InputLabel(target));
    app.hits.add(value_rect, HitId::Input(target));
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

fn one_field(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    if form.takes_message() {
        form.no_people_shown();
        return starting_chat(frame, app, area, form);
    }
    let show_search = matches!(form.stage, Stage::Direct | Stage::Invite)
        && form.busy.is_none()
        && (!form.user_results.is_empty() || form.user_searching || form.user_more);
    if !show_search {
        form.no_people_shown();
    }
    let list_rows = if show_search {
        let people = form.user_results.len().min(USER_SEARCH_MAX_ROWS);
        (people + usize::from(form.user_more)).max(1) as u16
    } else {
        0
    };
    let accepts = form.accepts();
    let (hint, label, action) = match form.stage {
        Stage::Invite if accepts => (
            format!(
                "Let this person into {}?",
                form.room.as_ref().map_or("this room", |(_, name)| name)
            ),
            "User ID",
            " Accept ",
        ),
        Stage::Invite => (
            format!(
                "Who to invite to {}? Search by name or enter @name:server.",
                form.room.as_ref().map_or("this room", |(_, name)| name)
            ),
            "User ID",
            " Invite ",
        ),
        Stage::Direct
        | Stage::Choose
        | Stage::Create
        | Stage::CreateSpace
        | Stage::Browse
        | Stage::Preview => (DIRECT_HINT.to_owned(), "User ID", " Start chat "),
    };
    let box_w = 66u16.min(area.width.saturating_sub(2));
    let inner_w = box_w.saturating_sub(4).max(1) as usize;
    let mut hint_lines = crate::text::wrap_at_spaces(&hint, inner_w);
    let full_hint = u16::try_from(hint_lines.len()).unwrap_or(u16::MAX);
    // Keep desktop identical when the hint fits in 1–2 rows (`hint_slot = 3`,
    // `height = 11 + list_rows + show_search`), and grow when narrow widths wrap further.
    let hint_slot = full_hint.max(2).saturating_add(1);
    // An invitation says what the person can read of the past, under the switch for it
    // where the user has one.
    let offered = form.share_offered();
    let switch_row = u16::from(offered);
    let note_indent = if offered { SHARE_INDENT } else { 0 };
    let note_lines = form.past_note().map_or_else(Vec::new, |note| {
        crate::text::wrap_at_spaces(note, inner_w.saturating_sub(note_indent).max(1))
    });
    let note_rows = u16::try_from(note_lines.len()).unwrap_or(u16::MAX);
    // What was written while the chat was being made, and it was not: it goes along with the
    // next try. (Never in an invitation: the row is that of its switch.)
    let kept = form.stage == Stage::Direct && form.message_written();
    let switch_row = switch_row + u16::from(kept);
    // Two rows from the start: the popup does not jump when the switch comes.
    let past_rows = if kept {
        2
    } else if note_rows == 0 {
        0
    } else {
        switch_row
            .saturating_add(note_rows)
            .max(2)
            .saturating_add(1)
    };
    let msg_lines = message_text(form).map_or(0, |(text, _)| {
        u16::try_from(wrap(&text, inner_w).len()).unwrap_or(u16::MAX)
    });
    let controls_full = 4u16
        .saturating_add(msg_lines.max(2))
        .saturating_add(past_rows)
        .saturating_add(list_rows)
        .saturating_add(u16::from(show_search));
    let height = hint_slot.saturating_add(controls_full).saturating_add(2);
    form.message_drawn(&[]);
    let Some(rect) = centered(area, 66, height) else {
        return;
    };
    let busy = form.busy.is_some();
    let has_msg = busy || form.error.is_some();
    // Why the switch went off has to be on screen, or it stays off: where the window is that
    // low, the people found give way to it, and then the field.
    let doubted = form.says_doubt();
    let field_row = u16::from(!doubted || rect.height.saturating_sub(2) > switch_row + 2);
    let mut title = if accepts {
        "Accept a join request".to_owned()
    } else {
        form.stage.title().to_owned()
    };
    let title_w = usize::from(rect.width.saturating_sub(4));
    if field_row == 0 {
        // Nothing is typed into a field that is not there, and whom this is about is said
        // all the same.
        form.focus = NewPopup::SHARE;
        let person = sanitize_line(form.user.as_str());
        let what = if accepts { "Accept" } else { "Invite" };
        title = truncate(&format!("{what} {person}"), title_w);
    }
    let mut keys = footer(form);
    // Too long for a phone, where the switch is tapped: its key gives way, not Enter.
    if offered && !busy && width(keys) > title_w {
        keys = if accepts {
            "Enter accept · Esc close"
        } else {
            "Enter invite · Esc close"
        };
    }
    let inner = message_popup(frame, app, area, rect, (&title, keys));
    let theme = app.theme.clone();
    // It gives way to the button and the error.
    let kept = kept && inner.height > 3;
    let switch_row = u16::from(offered || kept);

    let (hint_h, input_y, shown_list_rows, past_y, note_h, btn_row, msg_row) = if inner.height
        >= hint_slot.saturating_add(controls_full)
    {
        let iy = hint_slot;
        let py = iy + if show_search { 2 + list_rows } else { 2 };
        let by = py + past_rows;
        (full_hint, iy, list_rows, py, note_rows, by, by + 2)
    } else {
        // Short screen: explanation gives way first, and search result rows are capped
        // so the input, the switch, the action button, and any error/status always stay
        // visible. What is left goes to the rest of the error, to what the switch
        // means, and then to the explanation. While something is waited for there is no
        // button, and its row is the waiting text's.
        let btn_h = u16::from(!busy);
        let msg_min = if doubted {
            msg_lines.min(inner.height.saturating_sub(field_row + switch_row + 1))
        } else {
            u16::from(has_msg)
        };
        let shown_list_rows = list_rows.min(inner.height.saturating_sub(2 + switch_row + msg_min));
        let min_controls = field_row + shown_list_rows + switch_row + btn_h + msg_min;
        let ib_gap = u16::from(!busy && inner.height > min_controls);
        let bm_gap = u16::from(if busy {
            inner.height > min_controls - msg_min + msg_lines
        } else {
            has_msg && inner.height >= min_controls + 2
        });
        let controls = min_controls + ib_gap + bm_gap;
        let spare = inner.height.saturating_sub(controls);
        let spare = spare - msg_lines.saturating_sub(msg_min).min(spare);
        let note_h = if note_rows <= spare { note_rows } else { 0 };
        let spare = spare - note_h;
        // All of the explanation, or what it says about the field alone, or none of it:
        // cut in the middle it would leave out what an address looks like.
        if full_hint >= spare && !accepts {
            hint_lines =
                crate::text::wrap_at_spaces("Search by name or enter @name:server.", inner_w);
        }
        let (hh, hgap) = match u16::try_from(hint_lines.len()) {
            Ok(lines) if lines < spare => (lines, 1),
            _ => (0, 0),
        };
        let iy = hh + hgap;
        let py = iy + field_row + shown_list_rows;
        let by = py + switch_row + note_h + ib_gap;
        let my = by + btn_h + bm_gap;
        (hh, iy, shown_list_rows, py, note_h, by, my)
    };

    for (i, line) in hint_lines.into_iter().take(usize::from(hint_h)).enumerate() {
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Muted))),
            row(inner, i as u16),
        );
    }
    let input = row(inner, if field_row > 0 { input_y } else { u16::MAX });
    app.hits.add(input, hit(Click::Slot(0)));
    let value = match form.stage {
        Stage::Direct
        | Stage::Invite
        | Stage::Choose
        | Stage::Create
        | Stage::CreateSpace
        | Stage::Browse
        | Stage::Preview => &mut form.user,
    };
    let typing = !busy && form.focus == 0;
    let (cursor, value_rect) = field(frame, &theme, input, label, value, false, typing);
    if !busy {
        app.hits
            .add(input, HitId::InputLabel(InputTarget::NewField(0)));
        app.hits
            .add(value_rect, HitId::Input(InputTarget::NewField(0)));
    }
    // On no rows too: they are back where they were with the next one.
    if show_search {
        let rows = Rect::new(inner.x, inner.y + input_y + 1, inner.width, shown_list_rows)
            .intersection(inner);
        user_search_rows(frame, app, &theme, rows, form);
    }
    if kept {
        let at = row(inner, past_y);
        field(
            frame,
            &theme,
            at,
            "Message",
            &mut form.message,
            false,
            false,
        );
    }
    if offered {
        let rect = row(inner, past_y);
        share_switch(frame, &theme, rect, form, !busy);
        app.hits.add(rect, hit(Click::Flip(NewPopup::SHARE)));
    }
    for (i, line) in note_lines.into_iter().take(usize::from(note_h)).enumerate() {
        let rect = row(inner, past_y + switch_row + i as u16);
        frame.render_widget(
            Line::from(Span::styled(
                format!("{:note_indent$}{line}", ""),
                theme.style(Role::Muted),
            )),
            rect,
        );
        if offered {
            app.hits.add(rect, hit(Click::Flip(NewPopup::SHARE)));
        }
    }
    let buttons = row(inner, btn_row);
    if !busy && buttons.width > 0 {
        let w = (width(action) as u16).min(buttons.width);
        let rect = Rect::new(buttons.x, buttons.y, w, 1);
        button(frame, &theme, rect, action, true);
        app.hits.add(rect, hit(Click::Submit));
    }
    message(frame, &theme, form, inner, msg_row);
    let said = message_text(form).map_or_else(Vec::new, |(text, _)| wrap(&text, inner_w));
    let rows = usize::from(inner.height.saturating_sub(msg_row)).min(said.len());
    form.message_drawn(&said[..rows]);
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// `[x] Share past messages`: whether the person invited is sent the keys to them.
fn share_switch(frame: &mut Frame, theme: &Theme, rect: Rect, form: &NewPopup, live: bool) {
    if rect.width == 0 {
        return;
    }
    let (mark, mark_role) = if form.share_past {
        ("[x] ", Role::StatusOk)
    } else {
        ("[ ] ", Role::Muted)
    };
    let label_role = if live && form.focus == NewPopup::SHARE {
        Role::TitleFocused
    } else {
        Role::Text
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        rect,
        &Line::from(vec![
            Span::styled(mark, theme.style(mark_role)),
            Span::styled("Share past messages", theme.style(label_role)),
        ]),
    );
}

fn browse(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let Some(rect) = centered(area, 76, 24) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();

    let search_rect = row(inner, NewPopup::DIR_SEARCH as u16);
    app.hits
        .add(search_rect, hit(Click::Slot(NewPopup::DIR_SEARCH)));
    let (search_cursor, search_val) = field(
        frame,
        &theme,
        search_rect,
        "Search",
        &mut form.dir_query,
        false,
        !busy && form.focus == NewPopup::DIR_SEARCH,
    );
    if !busy {
        app.hits.add(
            search_rect,
            HitId::InputLabel(InputTarget::NewField(NewPopup::DIR_SEARCH)),
        );
        app.hits.add(
            search_val,
            HitId::Input(InputTarget::NewField(NewPopup::DIR_SEARCH)),
        );
    }

    let server_rect = row(inner, NewPopup::DIR_SERVER as u16);
    app.hits
        .add(server_rect, hit(Click::Slot(NewPopup::DIR_SERVER)));
    let (server_cursor, server_val) = field(
        frame,
        &theme,
        server_rect,
        "Server",
        &mut form.dir_server,
        false,
        !busy && form.focus == NewPopup::DIR_SERVER,
    );
    if !busy {
        app.hits.add(
            server_rect,
            HitId::InputLabel(InputTarget::NewField(NewPopup::DIR_SERVER)),
        );
        app.hits.add(
            server_val,
            HitId::Input(InputTarget::NewField(NewPopup::DIR_SERVER)),
        );
    }
    if form.dir_server.as_str().is_empty()
        && (busy || form.focus != NewPopup::DIR_SERVER)
        && let Some(hs) = &form.dir_default_server
        && server_val.width > 0
    {
        let hint = truncate(
            &format!("this server ({})", sanitize_line(hs)),
            server_val.width as usize,
        );
        frame.render_widget(
            Line::from(Span::styled(hint, theme.style(Role::Muted))),
            server_val,
        );
    }

    let status_rect = row(inner, 2);
    let address = form.dir_address();
    let own_server = form.dir_server.as_str().trim().is_empty();
    let no_words = form.dir_query.as_str().trim().is_empty();
    // The server whose list is shown when ours had nothing (matrix.org).
    let fallback = form.dir_fallback.as_deref().map(sanitize_line);
    let (status, status_role) =
        if let Some(err) = form.dir_error.as_deref().filter(|_| address.is_some()) {
            (sanitize_line(err), Role::Error)
        } else if let Some(address) = &address {
            let status = match address {
                BrowseTarget::Room { .. } => "A room's address: Enter shows the room.",
                BrowseTarget::Person(_) => "A person's address: Enter shows their profile.",
            };
            (status.to_owned(), Role::Text)
        } else if let (true, Some(fallback)) = (form.dir_searching, &fallback) {
            (
                format!("Nothing on this server; searching {fallback}…"),
                Role::Muted,
            )
        } else if form.dir_searching {
            ("Searching public rooms…".to_owned(), Role::Muted)
        } else if let Some(err) = &form.dir_error {
            (sanitize_line(err), Role::Error)
        } else if let (true, Some(fallback)) = (form.dir_results.is_empty(), &fallback) {
            let matching = if no_words { "" } else { "matching " };
            (
                format!("No {matching}public rooms here or on {fallback}."),
                Role::Muted,
            )
        } else if form.dir_results.is_empty() && no_words {
            let which = if own_server { "This" } else { "That" };
            (
                format!("{which} server lists no public rooms."),
                Role::Muted,
            )
        } else if form.dir_results.is_empty() {
            ("No matching public rooms found.".to_owned(), Role::Muted)
        } else {
            let plus = if form.dir_has_more { "+" } else { "" };
            let more = if form.dir_loading_more {
                " · loading more…"
            } else {
                ""
            };
            let found = format!("{}{plus} public rooms", form.dir_results.len());
            let found = match &fallback {
                Some(fallback) => format!("{found} on {fallback} (none on this server)"),
                None => found,
            };
            let status = format!("{found}{more}");
            // What else Search takes, while there is room for it on the line.
            let tip = " · Search also takes an address or a link";
            let status = if no_words && width(&status) + width(tip) <= status_rect.width as usize {
                format!("{status}{tip}")
            } else {
                status
            };
            (status, Role::Muted)
        };
    frame.render_widget(
        Line::from(Span::styled(
            truncate(&status, status_rect.width as usize),
            theme.style(status_role),
        )),
        status_rect,
    );

    let list_top = 3u16;
    if let Some(address) = &address {
        // Only the room (or person) named; the list is not drawn under it.
        let (target, hint) = match address {
            BrowseTarget::Room { target, .. } => (target, "Enter or a click shows this room"),
            BrowseTarget::Person(user_id) => (user_id, "Enter or a click shows their profile"),
        };
        address_row(frame, app, inner, list_top, target, hint, busy);
        if let Some(cursor) = search_cursor.or(server_cursor) {
            frame.set_cursor_position(cursor);
        }
        return;
    }
    if form.dir_results.is_empty()
        && !form.dir_searching
        && form.dir_error.is_none()
        && inner.height > list_top + 1
    {
        // Where else to look: the user may not know that each server has its own list.
        let elsewhere = match (own_server, &fallback) {
            (true, None) => {
                "Each server lists its own public rooms. To look at another one, type its \
                 name under Server (Tab), for example matrix.org. "
            }
            (true, Some(_)) => {
                "Each server lists its own public rooms. To look at another one, type its \
                 name under Server (Tab). "
            }
            (false, _) => "",
        };
        let text = format!(
            "{elsewhere}To open a room that is not listed, paste its address, like \
             #room:server, or a matrix.to link into Search."
        );
        let area = Rect::new(
            inner.x + 2,
            inner.y + list_top + 1,
            inner.width.saturating_sub(4),
            inner.height - list_top - 1,
        );
        frame.render_widget(
            Paragraph::new(text)
                .style(theme.style(Role::Muted))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
    let avail = inner.height.saturating_sub(list_top) as usize;
    let per_page = (avail / 2).max(1);
    let len = form.dir_results.len();
    form.dir_place.show(per_page, 2, len);

    for (offset, idx) in (form.dir_place.scroll..len).take(per_page).enumerate() {
        let top = list_top + offset as u16 * 2;
        if top >= inner.height {
            break;
        }
        let r1 = row(inner, top);
        let r2 = row(inner, top + 1);
        let entry = &form.dir_results[idx];
        let selected = idx == form.dir_place.selected;
        let marker = if selected { "› " } else { "  " };
        let clean_name = entry.name.as_deref().map(sanitize_line);
        let clean_alias = entry.alias.as_deref().map(sanitize_line);
        let clean_id = sanitize_line(&entry.room_id);
        let title_str = clean_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(clean_alias.as_deref())
            .unwrap_or(&clean_id);

        let mut badges: Vec<(&str, Role)> = Vec::new();
        if entry.joined {
            badges.push((" [joined]", Role::StatusOk));
        } else if entry.knock {
            badges.push((" [ask to join]", Role::Muted));
        }
        if entry.world_readable {
            badges.push((" [world readable]", Role::Muted));
        }
        let members_str = format!(" {}m", entry.joined_members);
        let reserved =
            width(&members_str) + badges.iter().map(|(b, _)| width(b)).sum::<usize>() + 6; // marker(2) + tile(2) + space(1) + safety(1)

        let title_budget = (r1.width as usize).saturating_sub(reserved).max(4);
        let title_shown = truncate(title_str, title_budget);
        let mut used = width(marker) + 3 + width(&title_shown);
        let alias_extra = clean_alias
            .as_deref()
            .filter(|a| *a != title_str && !a.is_empty());

        let name_style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        let mut spans = vec![
            Span::styled(marker, theme.style(Role::TitleFocused)),
            avatar_tile(&theme, &entry.room_id, title_str),
            Span::raw(" "),
            Span::styled(title_shown, name_style),
        ];
        if let Some(alias) = alias_extra {
            let room_for_alias =
                (r1.width as usize).saturating_sub(used + reserved.saturating_sub(6) + 2);
            if room_for_alias >= 6 {
                let a = truncate(alias, room_for_alias);
                used += 1 + width(&a);
                spans.push(Span::raw(" "));
                spans.push(Span::styled(a, theme.style(Role::Muted)));
            }
        }
        for (badge, role) in badges {
            if used + width(badge) + width(&members_str) <= r1.width as usize {
                used += width(badge);
                spans.push(Span::styled(badge, theme.style(role)));
            }
        }
        let gap = (r1.width as usize).saturating_sub(used + width(&members_str));
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(gap)));
        }
        spans.push(Span::styled(members_str, theme.style(Role::Muted)));
        crate::ui::draw_line(frame.buffer_mut(), r1, &Line::from(spans));

        if r2.height > 0 {
            let clean_topic = entry
                .topic
                .as_deref()
                .map(sanitize_line)
                .filter(|t| !t.is_empty());
            let sub = if let Some(topic) = clean_topic {
                topic
            } else if alias_extra.is_none() && clean_name.as_deref().is_some_and(|n| !n.is_empty())
            {
                clean_id.clone()
            } else {
                String::new()
            };
            if !sub.is_empty() {
                let text = format!(
                    "     {}",
                    truncate(&sub, r2.width.saturating_sub(5) as usize)
                );
                frame.render_widget(Line::from(Span::styled(text, theme.style(Role::Muted))), r2);
            }
        }
        if !busy {
            app.hits.add(r1, hit(Click::BrowseRow(idx)));
            if r2.height > 0 {
                app.hits.add(r2, hit(Click::BrowseRow(idx)));
            }
        }
    }

    if let Some(cursor) = search_cursor.or(server_cursor) {
        frame.set_cursor_position(cursor);
    }
}

/// Browse's one row when its search field holds an address: the room or person, to be
/// shown with Enter or a click. On a short screen the second line (the `hint`) goes first.
fn address_row(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    top: u16,
    target: &str,
    hint: &str,
    busy: bool,
) {
    if top >= inner.height {
        return;
    }
    let theme = &app.theme;
    let (r1, r2) = (row(inner, top), row(inner, top + 1));
    let shown = sanitize_line(target);
    let title = truncate(&shown, (r1.width as usize).saturating_sub(6).max(4));
    let line = Line::from(vec![
        Span::styled("› ", theme.style(Role::TitleFocused)),
        avatar_tile(theme, target, &shown),
        Span::raw(" "),
        Span::styled(title, theme.style(Role::TitleFocused)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), r1, &line);
    if !busy {
        app.hits.add(r1, hit(Click::BrowseAddress));
    }
    if top + 1 >= inner.height {
        return;
    }
    let hint = truncate(hint, (r2.width as usize).saturating_sub(5));
    frame.render_widget(
        Line::from(Span::styled(
            format!("     {hint}"),
            app.theme.style(Role::Muted),
        )),
        r2,
    );
    if !busy {
        app.hits.add(r2, hit(Click::BrowseAddress));
    }
}

fn preview(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    // As `centered` and `popup` leave it.
    let inner_w = 66
        .min(area.width.saturating_sub(2))
        .saturating_sub(4)
        .max(1) as usize;
    let has_reason = form.preview_has_reason();
    let msg_text = form
        .busy
        .map(str::to_owned)
        .or_else(|| form.error.as_deref().map(crate::text::sanitize));
    let msg_lines = msg_text
        .as_deref()
        .map_or(0u16, |t| wrap(t, inner_w).len().clamp(1, 3) as u16);
    let body_rows: u16 = if form.preview_loading {
        4
    } else if let Some(p) = &form.preview {
        let topic_rows = p
            .topic
            .as_deref()
            .map(sanitize_line)
            .filter(|t| !t.is_empty())
            .map_or(0u16, |t| wrap(&t, inner_w).len().min(3) as u16 + 1);
        2 + topic_rows + 6
    } else {
        4
    };
    let tail_rows = if msg_lines > 0 { 1 + msg_lines } else { 0 };
    let labels: Vec<&str> = form
        .preview_buttons()
        .iter()
        .map(|btn| btn.label())
        .collect();
    let placed = super::devices::button_rows(&labels, inner_w);
    let button_rows = placed.last().map_or(0, |(row, _)| row + 1);
    let desired_h = (body_rows + u16::from(has_reason) * 2 + button_rows + tail_rows + 2).max(7);
    let Some(rect) = centered(area, 66, desired_h) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let mut y = 0u16;
    // The reason and the buttons always show, right below one another in a low window: what
    // is said of the room gives way to them.
    let content = inner
        .height
        .saturating_sub(button_rows + u16::from(has_reason));
    let below_head = if content > 2 { 2 } else { 1 };

    if form.preview_loading {
        let target = truncate(&sanitize_line(&form.preview_target), inner.width as usize);
        frame.render_widget(
            Line::from(Span::styled(target, theme.style(Role::TitleFocused))),
            row(inner, y),
        );
        y = below_head;
        if y < content {
            frame.render_widget(
                Line::from(Span::styled(
                    "Loading room preview…",
                    theme.style(Role::Muted),
                )),
                row(inner, y),
            );
        }
        y += 2;
    } else if let Some(p) = &form.preview {
        let clean_name = p.name.as_deref().map(sanitize_line);
        let clean_alias = p.canonical_alias.as_deref().map(sanitize_line);
        let clean_id = sanitize_line(&p.room_id);
        let title_str = clean_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(clean_alias.as_deref())
            .unwrap_or(&clean_id);
        let membership_badge = match p.membership {
            PreviewMembership::Joined => Some((" · already joined", Role::StatusOk)),
            PreviewMembership::Invited => Some((" · invited", Role::TitleFocused)),
            PreviewMembership::Knocked => Some((" · request pending", Role::Muted)),
            PreviewMembership::Banned => Some((" · banned", Role::Error)),
            PreviewMembership::None => None,
        };
        let badge_w = membership_badge.map_or(0, |(b, _)| width(b));
        let mut head = vec![
            avatar_tile(&theme, &p.room_id, title_str),
            Span::raw(" "),
            Span::styled(
                truncate(
                    title_str,
                    (inner.width as usize).saturating_sub(3 + badge_w),
                ),
                theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some((badge, role)) = membership_badge {
            head.push(Span::styled(badge, theme.style(role)));
        }
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &Line::from(head));
        y += 2;

        if let Some(topic) = &p.topic {
            let clean_topic = sanitize_line(topic);
            if !clean_topic.is_empty() {
                let non_topic = 10 + usize::from(has_reason) * 2;
                let max_topic = (inner.height as usize).saturating_sub(non_topic).min(3);
                let lines = wrap(&clean_topic, inner.width.max(1) as usize);
                for line in lines.into_iter().take(max_topic) {
                    if y + 5 < inner.height {
                        frame.render_widget(
                            Line::from(Span::styled(line, theme.style(Role::Muted))),
                            row(inner, y),
                        );
                        y += 1;
                    }
                }
                y += 1;
            }
        }

        let join_rule_str = p.join_rule.label();
        let (enc_str, enc_role) = match p.encrypted {
            Some(true) => ("on", Role::StatusOk),
            Some(false) => ("off · not encrypted", Role::Text),
            None => ("unknown", Role::Muted),
        };
        let history_str = if p.world_readable {
            "world readable (anyone can read)"
        } else {
            "members only"
        };
        let address = clean_alias
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| clean_id.clone());
        let facts: [(&str, String, Role); 5] = [
            ("Address", address, Role::Text),
            ("Members", p.joined_members.to_string(), Role::Text),
            ("Join rule", join_rule_str.to_owned(), Role::Text),
            ("Encryption", enc_str.to_owned(), enc_role),
            ("History", history_str.to_owned(), Role::Text),
        ];
        const LABEL_W: usize = 13;
        for (label, value, role) in facts {
            if y + u16::from(has_reason) * 2 + 1 + button_rows >= inner.height {
                break;
            }
            let r = row(inner, y);
            let shown = truncate(&value, (r.width as usize).saturating_sub(LABEL_W));
            crate::ui::draw_line(
                frame.buffer_mut(),
                r,
                &Line::from(vec![
                    Span::styled(format!("{label:<LABEL_W$}"), theme.style(Role::Muted)),
                    Span::styled(shown, theme.style(role)),
                ]),
            );
            y += 1;
        }
        y += 1;
    } else {
        let target = truncate(&sanitize_line(&form.preview_target), inner.width as usize);
        frame.render_widget(
            Line::from(Span::styled(target, theme.style(Role::TitleFocused))),
            row(inner, y),
        );
        y = below_head;
        if y < content {
            frame.render_widget(
                Line::from(Span::styled(
                    truncate(
                        "Preview unavailable; you can still try joining or asking to join.",
                        inner.width as usize,
                    ),
                    theme.style(Role::Muted),
                )),
                row(inner, y),
            );
        }
        y += 2;
    }

    let mut cursor = None;
    let gap = u16::from(has_reason && y + 2 + button_rows <= inner.height);
    y = y.min(content - gap.min(content));
    if form.preview_has_reason() && y < inner.height {
        let reason_rect = row(inner, y);
        app.hits.add(reason_rect, hit(Click::Slot(0)));
        let (c, val_rect) = field(
            frame,
            &theme,
            reason_rect,
            "Reason",
            &mut form.preview_reason,
            false,
            !busy && form.focus == 0,
        );
        if !busy {
            app.hits
                .add(reason_rect, HitId::InputLabel(InputTarget::NewField(0)));
            app.hits
                .add(val_rect, HitId::Input(InputTarget::NewField(0)));
        }
        cursor = c;
        y += 1 + gap;
    }

    if !busy {
        let base = usize::from(form.preview_has_reason());
        // Where not even the buttons have their rows, the one with the focus is in sight.
        let focused = form.focus.checked_sub(base).and_then(|at| placed.get(at));
        let first = focused.map_or(0, |(line, _)| {
            let line = usize::from(*line);
            let rows = usize::from(inner.height.saturating_sub(y));
            crate::scroll::to_show(0, line..line + 1, rows, usize::from(button_rows)) as u16
        });
        for (idx, (label, (line, x))) in labels.into_iter().zip(placed).enumerate() {
            let Some(line) = line.checked_sub(first) else {
                continue;
            };
            let line = row(inner, y + line);
            let start = line.x + x;
            let w = (width(label) as u16).min(line.right().saturating_sub(start));
            let r = Rect::new(start, line.y, w, line.height);
            button(frame, &theme, r, label, form.focus == base + idx);
            app.hits.add(r, hit(Click::PreviewBtn(idx)));
        }
    }
    message(frame, &theme, form, inner, y + button_rows + 1);
    if let Some(c) = cursor {
        frame.set_cursor_position(c);
    }
}

/// The people found, below the field: as many as there is room for, with the highlighted one
/// among them, until the wheel or a swipe goes on through them.
fn user_search_rows(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rows: Rect,
    form: &mut NewPopup,
) {
    let max_rows = usize::from(rows.height);
    let found = form.user_results.len();
    if found == 0 && form.user_searching {
        let r = row(rows, 0);
        if r.width > 0 {
            frame.render_widget(
                Line::from(Span::styled("  Searching…", theme.style(Role::Muted))),
                r,
            );
        }
        return;
    }
    // On a low screen two of the people come before the hint, and it before the others: the
    // marks say that there are these, and nothing else says that the server has more.
    let hint = form.user_more && max_rows > found.min(2);
    let visible = (max_rows - usize::from(hint))
        .min(USER_SEARCH_MAX_ROWS)
        .min(found);
    if hint {
        let line = Line::from(Span::styled(
            format!("  {MORE_PEOPLE}"),
            theme.style(Role::Muted),
        ));
        let at = row(rows, visible as u16);
        crate::ui::draw_line(frame.buffer_mut(), at, &line);
    }
    let another = form.user_in_view != form.user_selected;
    form.user_in_view = form.user_selected;
    scroll::keep_in_sight(
        &mut form.user_scroll,
        &mut form.user_page,
        &mut (another && form.user_selected.is_some()),
        // Nobody is highlighted: a row that is in no list.
        form.user_selected.unwrap_or(usize::MAX),
        visible,
        found,
    );
    let start = form.user_scroll;
    for (offset, (i, person)) in form
        .user_results
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let whole = row(rows, offset as u16);
        if whole.width == 0 {
            continue;
        }
        // At the end of the first and the last row: that there are more. (On a single row both.)
        let above = offset == 0 && start > 0;
        let below = offset + 1 == visible && start + visible < found;
        let marks = match (above, below) {
            (true, true) => "▲▼",
            (true, false) => "▲",
            (false, true) => "▼",
            (false, false) => "",
        };
        let marks_w = width(marks) as u16;
        let r = Rect::new(whole.x, whole.y, whole.width.saturating_sub(marks_w), 1);
        let selected = form.user_selected == Some(i);
        let marker = if selected { "› " } else { "  " };
        let clean_name = person
            .display_name
            .as_deref()
            .map(sanitize_line)
            .filter(|s| !s.is_empty());
        let clean_id = sanitize_line(&person.user_id);
        let tile_text = clean_name.as_deref().unwrap_or(&clean_id);
        let mut used = 2usize;
        let mut spans = vec![Span::styled(marker, theme.style(Role::TitleFocused))];
        if r.width > 5 {
            spans.push(super::image::avatar_tile(theme, &person.user_id, tile_text));
            spans.push(Span::raw(" "));
            used += 3;
        }
        let show_info = selected && (r.width as usize) > used + 12;
        // With the blank before it; before the marks alone there is one as well, or they would
        // read as a part of the address.
        let info_w = if show_info {
            7
        } else {
            usize::from(!marks.is_empty())
        };
        let avail = (r.width as usize).saturating_sub(used + info_w);
        let text_style = if selected {
            theme.style(Role::TitleFocused)
        } else {
            theme.style(Role::Text)
        };
        match clean_name {
            Some(name) => {
                let id_len = width(&clean_id);
                if avail > id_len + 4 {
                    let name_max = avail - id_len - 2;
                    spans.push(Span::styled(truncate(&name, name_max), text_style));
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(clean_id, theme.style(Role::Muted)));
                } else {
                    spans.push(Span::styled(truncate(&name, avail), text_style));
                }
            }
            None => {
                spans.push(Span::styled(truncate(&clean_id, avail), text_style));
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), r, &Line::from(spans));
        app.hits.add(whole, HitId::UserSearchRow(i));
        frame.render_widget(
            Line::from(Span::styled(marks, theme.style(Role::Muted))),
            Rect::new(whole.right().saturating_sub(marks_w), whole.y, marks_w, 1),
        );
        if show_info {
            let info_rect = Rect::new(r.right().saturating_sub(6), r.y, 6, 1);
            frame.render_widget(
                Line::from(Span::styled(" info ", theme.style(Role::Pill))),
                info_rect,
            );
            app.hits.add(info_rect, HitId::UserSearchInfo(i));
        }
        if r.width > 5
            && let Some(url) = &person.avatar
        {
            let cells = Rect::new(r.x + 2, r.y, 2, 1);
            let avatar = Avatar::user(cells);
            draw_avatar(frame, &mut app.images, theme, url, avatar, false);
        }
    }
}

/// A labelled switch with the same label column as `field`.
fn switch(
    frame: &mut Frame,
    theme: &Theme,
    rect: Rect,
    label: &str,
    value: Vec<Span<'static>>,
    focused: bool,
) {
    if rect.width == 0 {
        return;
    }
    let label_style = if focused {
        theme.style(Role::TitleFocused)
    } else {
        theme.style(Role::Muted)
    };
    let mut spans = vec![Span::styled(format!("{label:<13}"), label_style)];
    spans.extend(value);
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
}

fn create(frame: &mut Frame, app: &mut App, area: Rect, form: &mut NewPopup) {
    let Some(rect) = centered(area, 66, 16) else {
        return;
    };
    let inner = popup(frame, app, area, rect, form.stage.title(), footer(form));
    let theme = app.theme.clone();
    let busy = form.busy.is_some();
    let focus = form.focus;
    let focused = |slot: usize| !busy && focus == slot;
    // Every other row when there is room; where there is none for all, the one with the
    // focus is in sight.
    let pitch = if inner.height >= 12 { 2 } else { 1 };
    let first = scroll::to_show(
        0,
        focus..focus + 1,
        inner.height as usize,
        NewPopup::BUTTON + 1,
    );
    let at = |slot: usize| {
        slot.checked_sub(first).map_or(Rect::default(), |line| {
            row(inner, (pitch - 1) + line as u16 * pitch)
        })
    };
    let mut cursor = None;

    for (slot, label, value) in [
        (NewPopup::NAME, "Name", &mut form.name),
        (NewPopup::TOPIC, "Topic", &mut form.topic),
    ] {
        let rect = at(slot);
        app.hits.add(rect, hit(Click::Slot(slot)));
        let (pos, value_rect) = field(frame, &theme, rect, label, value, false, focused(slot));
        cursor = cursor.or(pos);
        if !busy {
            app.hits
                .add(rect, HitId::InputLabel(InputTarget::NewField(slot)));
            app.hits
                .add(value_rect, HitId::Input(InputTarget::NewField(slot)));
        }
    }

    let arrow = theme.style(Role::StatusKey);
    let access = at(NewPopup::ACCESS);
    let text = if form.public {
        "Public · anyone can join by its address"
    } else {
        "Private · by invitation only"
    };
    switch(
        frame,
        &theme,
        access,
        "Access",
        vec![
            Span::styled("◂ ", arrow),
            Span::styled(
                truncate(text, access.width.saturating_sub(17) as usize),
                theme.style(Role::Text),
            ),
            Span::styled(" ▸", arrow),
        ],
        focused(NewPopup::ACCESS),
    );
    app.hits.add(access, hit(Click::Flip(NewPopup::ACCESS)));

    let extra = at(NewPopup::EXTRA);
    if form.public {
        app.hits.add(extra, hit(Click::Slot(NewPopup::EXTRA)));
        if form.alias.starts_with('#') {
            let (pos, value_rect) = field(
                frame,
                &theme,
                extra,
                "Address",
                &mut form.alias,
                false,
                focused(NewPopup::EXTRA),
            );
            cursor = cursor.or(pos);
            if !busy {
                app.hits.add(
                    extra,
                    HitId::InputLabel(InputTarget::NewField(NewPopup::EXTRA)),
                );
                app.hits.add(
                    value_rect,
                    HitId::Input(InputTarget::NewField(NewPopup::EXTRA)),
                );
            }
        } else if extra.width > 0 {
            const LABEL: usize = 13;
            let room = (extra.width as usize).saturating_sub(LABEL + 2);
            let view = form.alias.view(room, false);
            let is_focused = focused(NewPopup::EXTRA);
            let label_style = if is_focused {
                theme.style(Role::TitleFocused)
            } else {
                theme.style(Role::Muted)
            };
            let underline = "_".repeat(room.saturating_sub(width(&view.text)));
            crate::ui::draw_line(
                frame.buffer_mut(),
                extra,
                &Line::from(vec![
                    Span::styled(format!("{:<LABEL$}", "Address"), label_style),
                    Span::raw("#"),
                    Span::raw(view.text),
                    Span::styled(underline, theme.style(Role::Border)),
                ]),
            );
            if is_focused {
                let x =
                    extra.x + (LABEL + 1 + view.cursor_col).min(extra.width as usize - 1) as u16;
                cursor = cursor.or(Some(Position::new(x, extra.y)));
            }
            if !busy {
                app.hits.add(
                    Rect::new(extra.x, extra.y, (LABEL as u16 + 1).min(extra.width), 1),
                    HitId::InputLabel(InputTarget::NewField(NewPopup::EXTRA)),
                );
                app.hits.add(
                    Rect::new(
                        extra.x + LABEL as u16 + 1,
                        extra.y,
                        extra.width.saturating_sub(LABEL as u16 + 1),
                        1,
                    ),
                    HitId::Input(InputTarget::NewField(NewPopup::EXTRA)),
                );
            }
        }
    } else if form.stage == Stage::Create {
        let (dot, role) = if form.encrypted {
            ("● on", Role::StatusOk)
        } else {
            (
                "○ off · can be turned on in room settings later",
                Role::Muted,
            )
        };
        switch(
            frame,
            &theme,
            extra,
            "Encryption",
            vec![Span::styled(
                truncate(dot, extra.width.saturating_sub(13) as usize),
                theme.style(role),
            )],
            focused(NewPopup::EXTRA),
        );
        app.hits.add(extra, hit(Click::Flip(NewPopup::EXTRA)));
    }

    let buttons = at(NewPopup::BUTTON);
    if !busy && buttons.width > 0 {
        let label = if form.stage == Stage::CreateSpace {
            " Create space "
        } else {
            " Create room "
        };
        let w = (width(label) as u16).min(buttons.width);
        let rect = Rect::new(buttons.x, buttons.y, w, 1);
        button(frame, &theme, rect, label, form.focus == NewPopup::BUTTON);
        app.hits.add(rect, hit(Click::Submit));
    }
    message(
        frame,
        &theme,
        form,
        inner,
        (pitch - 1) + (NewPopup::BUTTON as u16 + 1) * pitch,
    );
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

// ----- room info ---------------------------------------------------------------------

const FACT_LABEL: usize = 12;
const ACTION_LABEL: usize = 18;
/// Lines of topic shown before it is cut.
const TOPIC_LINES: usize = 6;

/// One line of the scrolling part of the room info view.
enum Entry {
    Text(Line<'static>),
    /// Index into the popup's rows.
    Row(usize, InfoRow),
    /// Wrapped continuation line of a join request's reason.
    KnockReason(Line<'static>),
    /// Tappable pill buttons beneath a selected join request when they do not fit inline.
    KnockButtons(usize),
    /// The heading of the member list, with the filter.
    Members,
}

/// What the window says about the selected row, a hint or a question, and how much of the
/// list stands beside it.
pub(super) struct Words {
    pub(super) lines: Vec<String>,
    /// The row of the window the first line is on.
    pub(super) top: u16,
    /// Rows of the list, from the top of the window, those under the words included.
    pub(super) listed: usize,
    /// The sign that the list goes on, at the end of the last row.
    pub(super) more: &'static str,
}

impl Words {
    pub(super) fn rows(&self) -> std::ops::Range<u16> {
        self.top..self.top + self.lines.len() as u16
    }
}

/// The most rows a hint or a question takes.
const MOST_HINT_ROWS: usize = 4;

/// The sign that the list goes on below what is shown of it.
const MORE: &str = " ↓ more";

/// The sign that a list of `total` lines goes on after the first `listed_to`.
pub(super) fn more_after(listed_to: usize, total: usize) -> &'static str {
    if listed_to < total { MORE } else { "" }
}

/// Where the row that asks stands, and the question `prompt` beside it, in a window of
/// `height` rows of `room` columns. The row stays where it was (`stay`), or else is brought
/// into view. Of the list: the line that row is, the line it goes from now, all its lines.
/// `None` where the keys the question names cannot be read whole, or have no row at all.
pub(super) fn ask(
    prompt: &str,
    room: usize,
    height: u16,
    stay: Option<Stay>,
    (line, scroll, total): (usize, usize, usize),
) -> Option<(Stay, Words)> {
    ask_span(prompt, room, height, stay, (line, scroll, total), 1)
}

/// Like [`ask`], keeping `span` consecutive list lines (e.g. a join request row together
/// with its wrapped reason and button sub-row) clear of the question.
pub(super) fn ask_span(
    prompt: &str,
    room: usize,
    height: u16,
    stay: Option<Stay>,
    (line, scroll, total): (usize, usize, usize),
    span: u16,
) -> Option<(Stay, Words)> {
    let rows_of = |lines: usize| lines.min(MOST_HINT_ROWS).min(usize::from(height) - 1);
    if height < 2 {
        return None;
    }
    let span = span.max(1);
    let stay = stay.unwrap_or_else(|| {
        let lines = wrap_hint_with_more(prompt, room, MORE, MOST_HINT_ROWS).len();
        let rows = usize::from(height) - rows_of(lines);
        let first = scroll::to_show(scroll, line..line + usize::from(span), rows, total);
        Stay {
            row: (line - first) as u16,
            first,
            blank: 0,
        }
    });
    let goes_on = |listed: u16| {
        let lines = usize::from(listed.saturating_sub(stay.blank));
        more_after(stay.first + lines, total)
    };
    let pressed = || stay.row..stay.row.saturating_add(span).min(height);
    // On the last rows, where the last one has `sign` at its end; or right above the row, and
    // the sign has the last row to itself. `None` with a sign where the list ends.
    let place = |sign: &'static str| {
        let lines = wrap_hint_with_more(prompt, room, sign, MOST_HINT_ROWS).len();
        let rows = scroll::question_rows(height, pressed(), lines);
        if rows.end == height {
            let more = if sign.is_empty() {
                ""
            } else {
                goes_on(rows.start)
            };
            return (more == sign).then(|| Words {
                lines: wrap_hint_with_more(prompt, room, sign, rows.len()),
                top: rows.start,
                listed: usize::from(rows.start),
                more,
            });
        }
        let mut lines = wrap_hint_with_more(prompt, room, "", MOST_HINT_ROWS);
        if lines.len() > usize::from(stay.row) {
            lines = wrap_hint_with_more(prompt, room, "", usize::from(stay.row));
        }
        let listed = (height - 1).max(stay.row.saturating_add(span).min(height));
        Some(Words {
            top: stay.row - lines.len() as u16,
            lines,
            listed: usize::from(listed),
            more: if listed < height { goes_on(listed) } else { "" },
        })
    };
    let keys = confirm_keys(prompt);
    [MORE, ""]
        .into_iter()
        .filter_map(place)
        .find(|words| words.lines.join(" ").starts_with(keys))
        .map(|words| (stay, words))
}

/// Draws [`Words`] in the window `inner`.
pub(super) fn draw_words(frame: &mut Frame, theme: &Theme, inner: Rect, words: &Words, role: Role) {
    // The sign has the end of the last line, whatever else stands there.
    let more_w = width(words.more);
    let room = inner.width as usize;
    for (line, y) in words.lines.iter().zip(words.top..) {
        let space = if y + 1 == inner.height {
            room.saturating_sub(more_w)
        } else {
            room
        };
        crate::ui::draw_line(
            frame.buffer_mut(),
            row(inner, y),
            &Line::from(Span::styled(fit(line, space), theme.style(role))),
        );
    }
    if more_w > 0 && inner.height > 0 {
        let last = row(inner, inner.height - 1);
        let w = (more_w as u16).min(last.width);
        frame.render_widget(
            Line::from(Span::styled(words.more, theme.style(Role::Muted))),
            Rect::new(last.right() - w, last.y, w, 1),
        );
    }
}

fn fact(theme: &Theme, label: &str, value: String, role: Role, room: usize) -> Entry {
    Entry::Text(Line::from(vec![
        Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted)),
        Span::styled(
            truncate(&value, room.saturating_sub(FACT_LABEL)),
            theme.style(role),
        ),
    ]))
}

fn wrapped_fact(theme: &Theme, label: &str, value: &str, role: Role, room: usize) -> Vec<Entry> {
    let value_w = room.saturating_sub(FACT_LABEL).max(1);
    let indent = " ".repeat(FACT_LABEL);
    wrap_at_spaces(value, value_w)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let prefix = if i == 0 {
                Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted))
            } else {
                Span::raw(indent.clone())
            };
            Entry::Text(Line::from(vec![
                prefix,
                Span::styled(part, theme.style(role)),
            ]))
        })
        .collect()
}

fn retention_unit(n: u64, singular: &str, plural: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural}")
    }
}

pub(crate) fn format_retention_duration(d: std::time::Duration) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const YEAR: u64 = 365 * DAY;

    let secs = d.as_secs();
    if secs == 0 {
        return "0 seconds".to_owned();
    }
    if secs >= YEAR && secs.is_multiple_of(YEAR) {
        return retention_unit(secs / YEAR, "year", "years");
    }
    let days = secs / DAY;
    let hours = (secs % DAY) / HOUR;
    let minutes = (secs % HOUR) / MINUTE;
    let seconds = secs % MINUTE;

    let mut parts = Vec::with_capacity(2);
    for (value, singular, plural) in [
        (days, "day", "days"),
        (hours, "hour", "hours"),
        (minutes, "minute", "minutes"),
        (seconds, "second", "seconds"),
    ] {
        if value > 0 {
            parts.push(retention_unit(value, singular, plural));
            if parts.len() == 2 {
                break;
            }
        }
    }
    parts.join(" ")
}

pub(crate) fn format_retention(retention: RoomRetention) -> Option<String> {
    match (retention.min_lifetime, retention.max_lifetime) {
        (None, None) => None,
        (Some(min), None) => Some(format!(
            "Messages kept for at least {}",
            format_retention_duration(min)
        )),
        (None, Some(max)) => Some(format!(
            "Messages kept for up to {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) if min == max => Some(format!(
            "Messages kept for {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) => Some(format!(
            "Messages kept for {} to {}",
            format_retention_duration(min),
            format_retention_duration(max)
        )),
    }
}

fn info_rect(app: &App, frame: &Frame, area: Rect, width: u16, min: u16, max: u16) -> Option<Rect> {
    let mut rect = centered(area, width, area.height.saturating_sub(2).clamp(min, max))?;
    if area.bottom() == frame.area().bottom() {
        let status_h = super::status::height(app, area.width, area.height);
        let max_bottom = area.bottom().saturating_sub(status_h);
        if status_h > 1 && rect.bottom() > max_bottom {
            let trimmed = max_bottom.saturating_sub(rect.y);
            if trimmed >= 5 {
                rect.height = trimmed;
            }
        }
    }
    Some(rect)
}

fn bounded_knock_reason(raw: Option<&str>) -> Option<String> {
    raw.map(|r| truncate(sanitize_line(r).trim(), crate::model::Deletion::REASON_MAX))
        .filter(|r| !r.is_empty())
}

pub fn draw_info(frame: &mut Frame, app: &mut App, area: Rect, info: &mut InfoPopup) {
    let Some(rect) = info_rect(app, frame, area, 74, 5, 40) else {
        info.guard.hidden();
        info.address_guard.hidden();
        return;
    };
    let rows = info.rows();
    // Under one of the settings nobody sees the rows.
    let seen = info.on_top.page().is_none();
    if seen {
        info.guard.drawn();
    } else {
        info.guard.hidden();
    }
    info.selected = info.selected.min(rows.len().saturating_sub(1));
    let highlighted = info.guard.highlighted(info.selected);
    let current = highlighted.and_then(|at| rows.get(at)).copied();
    let choose = format!("{CHOOSE_ANOTHER} · Esc close");
    let footer = if info.on_top.field().is_some() {
        "Enter save · Esc cancel"
    } else if highlighted.is_none() {
        &choose
    } else if matches!(current, Some(InfoRow::Member(_))) {
        "Enter info · type to filter · Esc close"
    } else if matches!(current, Some(InfoRow::KnockRequest(_))) {
        if app.key_bar {
            "Tap accept, decline or ban · Esc close"
        } else {
            "Enter accept · Del decline · Alt-B ban · Esc close"
        }
    } else if matches!(current, Some(InfoRow::Child(_))) && info.can_edit_children() {
        if app.key_bar {
            "Enter open · Tap remove · Esc close"
        } else {
            "Enter open · Del remove · Esc close"
        }
    } else {
        "↑↓ select · Enter · Esc close"
    };
    let title = if info.space {
        "Space info"
    } else {
        "Room info"
    };
    let title = match at_stake(app, info.on_top.reason()) {
        Some(user_id) => title_naming(title, info.name_of(&user_id), &user_id, title_room(rect)),
        None => title.to_owned(),
    };
    let inner = popup(frame, app, area, rect, &title, footer);
    let theme = app.theme.clone();
    if inner.width < 8 || inner.height == 0 {
        return;
    }
    let room = inner.width as usize;

    // Servers accept nearly anything as a room id; the screen does not.
    let room_id = crate::text::sanitize_line(&info.room_id);
    // What scrolls: the room's description, what can be done, the members.
    let mut entries: Vec<Entry> = Vec::new();
    let name_style = theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD);
    entries.push(Entry::Text(Line::from(Span::styled(
        truncate(&crate::text::sanitize_line(&info.name), room),
        name_style,
    ))));
    match &info.details {
        Some(details) => {
            if !details.topic.is_empty() {
                let mut topic = wrap(&crate::text::sanitize(&details.topic), room);
                if topic.len() > TOPIC_LINES {
                    topic.truncate(TOPIC_LINES);
                    if let Some(last) = topic.last_mut() {
                        // One sign that there is more, also where the line was full.
                        let cut = truncate(last, room.saturating_sub(1));
                        *last = format!("{}…", cut.trim_end_matches('…'));
                    }
                }
                entries.extend(topic.into_iter().map(|line| Entry::Text(Line::from(line))));
            }
            entries.push(Entry::Text(Line::default()));
            if !info.pending() {
                let (alias, role) = match &details.alias {
                    Some(alias) => (alias.clone(), Role::Text),
                    None => ("none".to_owned(), Role::Muted),
                };
                entries.push(fact(&theme, "Address", alias, role, room));
            }
            let id_label = if info.space { "Space ID" } else { "Room ID" };
            entries.push(fact(&theme, id_label, room_id.clone(), Role::Text, room));
            if !info.pending() && !info.space {
                let (text, role) = match details.encrypted {
                    Some(true) => ("on", Role::StatusOk),
                    Some(false) => ("off · messages here are not encrypted", Role::Text),
                    None => ("unknown", Role::Muted),
                };
                entries.push(fact(&theme, "Encryption", text.to_owned(), role, room));
                if let Some(bridges) = app
                    .rooms
                    .iter()
                    .find(|r| r.id == info.room_id)
                    .map(|r| &r.bridges)
                    .filter(|b| !b.is_empty())
                {
                    entries.extend(wrapped_fact(
                        &theme,
                        "Bridge",
                        &format!("via {}", bridges.join(", ")),
                        Role::Text,
                        room,
                    ));
                }
            }
            let members = match (details.joined, details.invited) {
                (joined, 0) => format!("{joined}"),
                (joined, invited) => format!("{joined} · {invited} invited"),
            };
            entries.push(fact(&theme, "Members", members, Role::Text, room));
            if !details.in_spaces.is_empty() {
                entries.extend(wrapped_fact(
                    &theme,
                    "In spaces",
                    &details.in_spaces.join(", "),
                    Role::Text,
                    room,
                ));
            }
            if let Some(text) = details.retention.and_then(format_retention) {
                entries.extend(wrapped_fact(&theme, "Retention", &text, Role::Text, room));
            }
        }
        None => {
            entries.push(Entry::Text(Line::default()));
            let id_label = if info.space { "Space ID" } else { "Room ID" };
            entries.push(fact(&theme, id_label, room_id.clone(), Role::Text, room));
            if info.error.is_none() {
                entries.push(Entry::Text(Line::from(Span::styled(
                    "Loading…",
                    theme.style(Role::Muted),
                ))));
            }
        }
    }
    entries.push(Entry::Text(Line::default()));
    let mut knock_heading_done = false;
    let mut image_packs_heading_done = false;
    let mut heading_done = false;
    let mut banned_heading_done = false;
    for (index, row) in rows.iter().enumerate() {
        if matches!(row, InfoRow::KnockRequest(_)) && !knock_heading_done {
            knock_heading_done = true;
            let count = info
                .details
                .as_ref()
                .map_or(0, |details| details.knock_requests.len());
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                format!("Join requests ({count})"),
                theme.style(Role::SidebarSection),
            ))));
            for line in info
                .accepting_shares()
                .map_or_else(Vec::new, |text| wrap(text, room))
            {
                let line = Line::from(Span::styled(line, theme.style(Role::Muted)));
                entries.push(Entry::Text(line));
            }
        }
        if matches!(row, InfoRow::AddChild) {
            let (count, more) = info
                .details
                .as_ref()
                .and_then(|details| details.space.as_ref())
                .map_or((0, false), |space| (space.children.len(), space.more));
            let heading = if more {
                format!("Rooms (the first {count})")
            } else {
                format!("Rooms ({count})")
            };
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                heading,
                theme.style(Role::SidebarSection),
            ))));
        }
        if matches!(row, InfoRow::ImagePack(_)) && !image_packs_heading_done {
            image_packs_heading_done = true;
            entries.push(Entry::Text(Line::default()));
            entries.push(Entry::Text(Line::from(Span::styled(
                "Image packs",
                theme.style(Role::SidebarSection),
            ))));
        }
        if matches!(row, InfoRow::SettingsToggle) {
            entries.push(Entry::Text(Line::default()));
        }
        if matches!(row, InfoRow::Member(_)) {
            if !heading_done {
                heading_done = true;
                entries.push(Entry::Text(Line::default()));
                entries.push(Entry::Members);
            }
            if info.member(*row).is_some_and(|m| m.banned) && !banned_heading_done {
                banned_heading_done = true;
                entries.push(Entry::Text(Line::default()));
                entries.push(Entry::Text(Line::from(Span::styled(
                    "Banned",
                    theme.style(Role::SidebarSection),
                ))));
            }
        }
        entries.push(Entry::Row(index, *row));
        if let Some(req) = info.knock_request(*row) {
            let row_room = room.saturating_sub(2);
            let buttons = if Some(index) == highlighted && info.busy.is_none() {
                knock_buttons(req, false)
            } else {
                Vec::new()
            };
            let buttons_w = buttons_width(&buttons);
            let inline_buttons = !buttons.is_empty() && buttons_w + 12 <= row_room;
            let inline_buttons_w = if inline_buttons { buttons_w } else { 0 };
            if let Some(reason) = bounded_knock_reason(req.reason.as_deref()) {
                let clean_id = sanitize_line(&req.user_id);
                let fits_inline =
                    knock_id_and_reason(&clean_id, Some(&reason), row_room, inline_buttons_w).2;
                if !fits_inline {
                    let lines = if Some(index) == highlighted {
                        wrap(&reason, row_room.max(1))
                    } else {
                        wrap_hint_with_more(&reason, row_room.max(1), "", 2)
                    };
                    for line in lines {
                        entries.push(Entry::KnockReason(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(line, theme.style(Role::Text)),
                        ])));
                    }
                }
            }
            if !buttons.is_empty() && !inline_buttons {
                entries.push(Entry::KnockButtons(index));
            }
        }
    }
    if !heading_done
        && info
            .details
            .as_ref()
            .is_some_and(|d| !d.members.is_empty() || d.members_loading)
    {
        entries.push(Entry::Text(Line::default()));
        entries.push(Entry::Members);
        if !info.filter.is_empty() {
            entries.push(Entry::Text(Line::from(Span::styled(
                "  no member matches",
                theme.style(Role::Muted),
            ))));
        }
    }

    // Bottom rows are kept for the selected row's hint (wrapped when narrow) and "↓ more";
    // inline moderation prompts sit just above them. They have what the keys act on, so
    // in a low window the list gives way to them, down to one row.
    let has_status = inner.height >= 4;
    let height = inner.height as usize;
    let most = height.saturating_sub(usize::from(has_status) + 1);
    let prompt_rows: usize = if let Some(chooser) = info.on_top.roles() {
        RoleRows::new(chooser, room, most, None).all()
    } else if info.on_top.reason().is_some() {
        BAN_PROMPT_ROWS.min(most)
    } else {
        0
    };
    // What the list of roles asks has rows of its own, and the list behind it gives way to them.
    let role_question = RoleQuestion::open(app, room);
    let role_rows = |hint_rows: usize| {
        let most = height.saturating_sub(hint_rows + 1);
        let rows = |it| RoleRows::new(it, room, most, role_question.as_ref());
        info.on_top.roles().map(rows)
    };
    // What has to be in view: the selected row, or, while a filter is typed that
    // nobody matches, the line it is typed on. A row chosen since is shown.
    let typing_blind = info.typing_blind();
    let selected_line = entries.iter().position(|entry| match entry {
        Entry::Members => typing_blind,
        Entry::Row(index, _) => !typing_blind && *index == info.selected,
        Entry::Text(_) | Entry::KnockReason(_) | Entry::KnockButtons(_) => false,
    });
    let selected_end = selected_line.map_or(0, |start| {
        let mut end = start;
        if !typing_blind {
            while matches!(
                entries.get(end + 1),
                Some(Entry::KnockReason(_) | Entry::KnockButtons(_))
            ) {
                end += 1;
            }
        }
        end
    });
    // The row that asks stays where it was. A question is only open while it can be read:
    // where it cannot, the second press must not count.
    let prompt = match app.question() {
        Some(About::Row(question)) if seen => Some(confirm_prompt(info, question, app.key_bar)),
        _ => None,
    };
    let asked = prompt.as_ref().and_then(|prompt| {
        let line = selected_line.unwrap_or(info.scroll);
        let span = selected_line.map_or(1, |start| (selected_end - start + 1) as u16);
        let stay = Drawn::stay(info.drawn, inner, Some(line));
        let list = (line, info.scroll, entries.len());
        ask_span(&sanitize_line(prompt), room, inner.height, stay, list, span)
    });
    let asks = asked.is_some();
    if asks {
        app.question_is_shown();
    }
    let blank = asked.as_ref().map_or(0, |(stay, _)| stay.blank);
    let joined = info.selected_child().map(|child| app.child_joined(child));
    let prompt = prompt.filter(|_| asks);
    let (hint_text, hint_role) = status_text(info, prompt.as_deref(), current, joined, app.key_bar);
    let max_status_rows = if has_status {
        height
            .saturating_sub(prompt_rows + 2)
            .clamp(1, MOST_HINT_ROWS)
    } else {
        0
    };
    let more_after = |listed_to: usize| more_after(listed_to, entries.len());
    let mut hint_rows = 0;
    let words = if let Some((stay, words)) = asked {
        info.scroll = stay.first;
        info.page = height.saturating_sub(words.lines.len()).max(1);
        words
    } else {
        // An open list of roles stays where it is, wherever the list behind it goes on: its
        // hint has the rows that it needs with the sign at its end.
        let sign_after = |listed_to| match info.on_top.roles() {
            Some(_) => MORE,
            None => more_after(listed_to),
        };
        let prompt_rows = |status_rows| role_rows(status_rows).map_or(prompt_rows, RoleRows::all);
        let mut status_rows = if has_status {
            let guess_page = info
                .page
                .max(1)
                .min(height.saturating_sub(1 + prompt_rows(1)).max(1));
            let guess_more = sign_after(info.scroll + guess_page);
            wrap_hint_with_more(&hint_text, room, guess_more, max_status_rows)
                .len()
                .max(1)
        } else {
            0
        };
        let page_beside = |status_rows| {
            height
                .saturating_sub(status_rows + prompt_rows(status_rows))
                .max(1)
        };
        let initial_page = page_beside(status_rows);
        // Decide once before the hint-height loop whether to scroll the selected row into view,
        // so changing `status_rows` between passes cannot flip reveal on/off or leave `info.scroll`
        // stale when the loop finishes its iterations.
        // Another height or width brings it back only where it was in sight.
        let seen = info.line.is_none_or(|(first, last)| {
            (first..=last)
                .any(|line| scroll::was_in_sight(line, info.scroll, info.page, entries.len()))
        });
        let turned = info.drawn.is_some_and(|drawn| drawn.inner != inner);
        let reveal = info.reveal || ((info.page != initial_page || turned) && seen);
        let compute_scroll = |base_scroll: usize, cur_page: usize| -> usize {
            let mut scroll = base_scroll;
            if reveal && let Some(line) = selected_line {
                if info.selected == 0 && line < cur_page && !typing_blind {
                    // The first row: show the description above it as well.
                    scroll = 0;
                } else if line < scroll + 1 {
                    // With the line above it, which may be the members' heading, where there
                    // is a row for it.
                    scroll = line.saturating_sub(usize::from(cur_page > 1));
                } else if selected_end >= scroll + cur_page {
                    scroll = (selected_end + 1).saturating_sub(cur_page).min(line);
                }
            }
            scroll.min(entries.len().saturating_sub(cur_page))
        };

        let mut last_scroll = info.scroll;
        for _ in 0..3 {
            let cur_page = page_beside(status_rows);
            let scroll = compute_scroll(info.scroll, cur_page);
            last_scroll = scroll;
            if !has_status {
                break;
            }
            let pass_more = sign_after(scroll + cur_page);
            let next_rows = wrap_hint_with_more(&hint_text, room, pass_more, max_status_rows)
                .len()
                .max(1);
            if next_rows == status_rows {
                break;
            }
            status_rows = next_rows;
        }
        // Rebuild `page` from the final `status_rows` and always commit the final scroll so
        // the hint can never overlap the last row even when the loop runs all three passes.
        let page = page_beside(status_rows);
        let final_scroll = compute_scroll(last_scroll, page);
        let more = more_after(final_scroll + page);
        let lines = if has_status {
            wrap_hint_with_more(&hint_text, room, more, status_rows)
        } else {
            Vec::new()
        };
        info.scroll = final_scroll;
        info.page = page;
        hint_rows = status_rows;
        let beside = status_rows + prompt_rows(status_rows);
        Words {
            top: inner.height.saturating_sub(lines.len() as u16),
            lines,
            listed: page.min(height.saturating_sub(beside)),
            more: if has_status { more } else { "" },
        }
    };
    let role_rows = role_rows(hint_rows);
    info.reveal = false;
    info.line = selected_line.map(|line| (line, selected_end));
    let mut drawn = Drawn {
        inner,
        first: info.scroll,
        blank,
        rows: words.listed,
        asked: None,
    };
    if asks {
        drawn.asked = selected_line.and_then(|line| drawn.row_of(line));
    }
    info.drawn = Some(drawn);

    let busy = info.busy.is_some();
    let mut cursor = None;
    let listed = words.listed.saturating_sub(usize::from(blank));
    for (entry, y) in entries.iter().skip(info.scroll).take(listed).zip(blank..) {
        if words.rows().contains(&y) {
            continue;
        }
        let rect = Rect::new(inner.x, inner.y + y, inner.width, 1);
        if let Entry::Row(index, _) | Entry::KnockButtons(index) = entry
            && seen
        {
            info.guard.row_at(rect, *index);
        }
        match entry {
            Entry::Text(line) | Entry::KnockReason(line) => {
                crate::ui::draw_line(frame.buffer_mut(), rect, line);
            }
            Entry::KnockButtons(index) => {
                if let Some(req) = rows
                    .get(*index)
                    .copied()
                    .and_then(|r| info.knock_request(r))
                {
                    let full = knock_buttons(req, false);
                    let short = knock_buttons(req, true);
                    let (buttons, pill_rect) =
                        if 2 + tight_pills_width(&full) <= rect.width as usize {
                            (
                                full,
                                Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(2), 1),
                            )
                        } else if tight_pills_width(&full) <= rect.width as usize {
                            (full, rect)
                        } else {
                            (short, rect)
                        };
                    draw_pill_buttons(
                        frame,
                        app,
                        &theme,
                        pill_rect,
                        pill_rect.width as usize,
                        &buttons,
                    );
                }
            }
            Entry::Members => {
                let mut spans = vec![
                    Span::styled("Members", theme.style(Role::SidebarSection)),
                    Span::styled("  ⌕ ", theme.style(Role::StatusKey)),
                ];
                let note = match &info.details {
                    Some(details) if details.members_loading => "  loading…".to_owned(),
                    Some(details) if details.members_partial => {
                        format!("  only the {} known here", details.members.len())
                    }
                    Some(details) if details.members_error.is_some() => {
                        "  may be out of date".to_owned()
                    }
                    _ => String::new(),
                };
                let max_cols = room.saturating_sub(12);
                let hit_w = if info.filter.is_empty() {
                    spans.push(Span::styled(
                        "type to filter…",
                        theme.style(Role::Placeholder),
                    ));
                    rect.width.saturating_sub(11)
                } else {
                    let view = info.filter.view(max_cols, false);
                    let shown_w = width(&view.text);
                    // (What is open on top has the keys, and the cursor.)
                    if !info.on_top.is_open() {
                        let x = (rect.x + 11 + view.cursor_col as u16)
                            .min(rect.right().saturating_sub(1));
                        cursor = Some(Position::new(x, rect.y));
                    }
                    spans.push(Span::raw(view.text));
                    if note.is_empty() {
                        (max_cols + 1).min(rect.width.saturating_sub(11) as usize) as u16
                    } else {
                        (shown_w + 1).min(rect.width.saturating_sub(11) as usize) as u16
                    }
                };
                spans.push(Span::styled(note, theme.style(Role::Muted)));
                crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                if !busy && info.on_top.leaves_the_rows() {
                    app.hits.add(
                        Rect::new(rect.x, rect.y, 11.min(rect.width), 1),
                        HitId::InputLabel(InputTarget::InfoFilter),
                    );
                    app.hits.add(
                        Rect::new(rect.x + 11, rect.y, hit_w, 1),
                        HitId::Input(InputTarget::InfoFilter),
                    );
                }
            }
            Entry::Row(index, row) => {
                let selected = Some(*index) == highlighted;
                let at = info_row(frame, app, &theme, info, rect, *index, *row, selected, busy);
                cursor = at.or(cursor);
            }
        }
    }

    // They stand above the hint, however many rows that took.
    let prompt_area = Rect {
        height: inner.height - words.lines.len() as u16,
        ..inner
    };
    if let Some(prompt) = info.on_top.reason_mut() {
        let at = draw_ban_prompt(
            frame,
            app,
            &theme,
            prompt_area,
            prompt_rows,
            prompt,
            InputTarget::BanReason,
            hit(Click::Submit),
        );
        cursor = at.or(cursor);
    } else if let Some(rows) = role_rows
        && let Some(chooser) = info.on_top.roles_mut()
    {
        let area = Rect {
            height: inner.height - hint_rows as u16,
            ..inner
        };
        let option = |idx| hit(Click::RoleOption(idx));
        draw_role_chooser(frame, app, &theme, area, rows, chooser, option);
    }

    draw_words(frame, &theme, inner, &words, hint_role);
    if info.on_top.page().is_some() {
        draw_setting_subview(frame, app, area, info);
    } else if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// [`wrap_at_spaces`] for a hint, where a newline or a tab ends a word as a space does and
/// starts no line of its own.
fn wrap_words(text: &str, max: usize) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    wrap_at_spaces(&words.join(" "), max)
}

/// Wraps a Room Info hint across up to `max_rows` rows of `room` columns while keeping
/// `more` (`" ↓ more"` or `""`) right-aligned in its own slot on the final row. Where there is
/// no row for it, there is no line of it.
fn wrap_hint_with_more(text: &str, room: usize, more: &str, max_rows: usize) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    let more_w = width(more);
    let last_space = room.saturating_sub(more_w);
    if text.is_empty() || max_rows <= 1 || room == 0 {
        return vec![truncate(text, last_space)];
    }
    let mut lines = wrap_words(text, room);
    if lines.is_empty() {
        return vec![String::new()];
    }
    if more_w > 0
        && let Some(last) = lines.last()
        && width(last) > last_space
        && last_space > 0
        && lines.len() < max_rows
    {
        let tail = lines.pop().unwrap_or_default();
        lines.extend(wrap_words(&tail, last_space));
    }
    if lines.len() > max_rows {
        let keep = max_rows.saturating_sub(1);
        let overflow = lines[keep..].join(" ");
        lines.truncate(keep);
        lines.push(truncate(&overflow, last_space));
    } else if more_w > 0
        && let Some(last) = lines.last_mut()
        && width(last) > last_space
    {
        *last = truncate(last, last_space);
    }
    lines
}

/// What `question` says. The keys come first, up to the `·`: a narrow window may cut the
/// explanation, never them (see `confirm_keys`).
pub(super) fn confirm_prompt(info: &InfoPopup, question: &Confirm, touch: bool) -> String {
    let name = |user_id: &String| info.label(user_id);
    let key = if touch { "Tap" } else { "Del" };
    let enter = enter_or_tap(touch);
    let click = if touch { "Tap" } else { "Click" };
    match question {
        Confirm::Leave => info.leave_confirm(touch),
        Confirm::Remove(user_id) => format!(
            "{key} again to remove, Esc to keep · {} will be out of the room",
            name(user_id)
        ),
        Confirm::DeclineKnock(user_id) => format!(
            "{key} again to decline, Esc to keep · {} will not be invited",
            name(user_id)
        ),
        Confirm::Unban(user_id) => format!(
            "{key} again to unban, Esc to keep · {} will be allowed back",
            name(user_id)
        ),
        Confirm::Ignore(user_id) => format!(
            "Confirm ignore, Esc to stay · {}'s messages and invites will be hidden",
            name(user_id)
        ),
        Confirm::Unignore(user_id) => format!(
            "Confirm unignore, Esc to stay · {}'s messages will show again",
            name(user_id)
        ),
        // (Its button alone answers it: Enter on the row opens user info.)
        Confirm::NewChat(user_id) => format!(
            "{click} again to start one, Esc to stay · no chat with {} yet; they get an invitation",
            name(user_id)
        ),
        Confirm::RemoveFromSpace(_) => format!(
            "{enter} again to remove, Esc to keep · {} will no longer list this room",
            info.in_space
                .as_ref()
                .map_or("the space", |space| space.name.as_str())
        ),
        Confirm::RemoveChild(room_id) => format!(
            "{key} again to remove, Esc to keep · {} will no longer be in this space",
            info.children()
                .iter()
                .find(|child| child.room_id == *room_id && !child.name.is_empty())
                .map_or("the room", |child| child.name.as_str())
        ),
    }
}

/// The bottom line: what is being asked (`question`), what is under way, what went wrong, or
/// what the selected row is for. `joined`: whether we are in the selected room of a space.
fn status_text(
    info: &InfoPopup,
    question: Option<&str>,
    current: Option<InfoRow>,
    joined: Option<bool>,
    touch: bool,
) -> (String, Role) {
    // First, always: a question that can be answered must be the thing on screen.
    if let Some(question) = question {
        return (crate::text::sanitize_line(question), Role::Error);
    }
    if let Some(busy) = info.busy {
        return (busy.to_owned(), Role::Muted);
    }
    if let Some(error) = &info.error {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if let Some(notice) = &info.notice {
        return (crate::text::sanitize_line(notice), Role::StatusOk);
    }
    let members_error = info.details.as_ref().and_then(|d| d.members_error.as_ref());
    if let (Some(error), Some(InfoRow::Member(_))) = (members_error, current) {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if info.on_top.field().is_some() {
        return ("Enter to save, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.reason().is_some() {
        return ("Enter to ban, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.roles().is_some() {
        return (
            "↑↓ choose · Enter apply · Esc cancel".to_owned(),
            Role::Muted,
        );
    }
    if info.guard.nobody() {
        return ("That entry is gone.".to_owned(), Role::Muted);
    }
    let text = match current {
        Some(InfoRow::Favourite) => "Favourites are listed first in the room list.",
        Some(InfoRow::LowPriority) => "Low priority rooms are listed last in the room list.",
        Some(InfoRow::Notify) => "←→ choose which messages here notify you.",
        Some(InfoRow::Name | InfoRow::Topic) => "Enter to edit.",
        Some(InfoRow::Pinned) => "View and jump to pinned messages.",
        Some(InfoRow::Gallery) => "The pictures, videos and files sent here, newest first.",
        Some(InfoRow::Invite) => "Invite someone by user ID.",
        Some(InfoRow::OwnName) => "Set a display name just for this room (clear for default).",
        Some(InfoRow::AddToSpace) => "Pick one of your spaces to put this room into.",
        Some(InfoRow::RemoveFromSpace) => {
            return match &info.in_space {
                Some(space) if space.can_edit => (
                    format!("Takes this room out of {}; nobody leaves it.", space.name),
                    Role::Muted,
                ),
                Some(space) => (
                    format!(
                        "Read-only: you are not allowed to change the rooms of {}.",
                        space.name
                    ),
                    Role::Muted,
                ),
                None => (String::new(), Role::Muted),
            };
        }
        Some(InfoRow::AddChild) => {
            if info.can_edit_children() {
                "Pick one of your rooms to put into this space."
            } else {
                "Read-only: you are not allowed to add rooms to this space."
            }
        }
        Some(row @ InfoRow::Child(_)) => match info.child(row) {
            Some(child) => {
                return (
                    child_hint(child, joined.unwrap_or(false), info.can_edit_children()),
                    Role::Muted,
                );
            }
            None => "",
        },
        Some(row @ InfoRow::ImagePack(_)) => match info.image_pack(row) {
            Some(pack) if pack.is_enabled_globally => "Used in all rooms — Enter to use only here.",
            Some(_) => "Use this pack in all rooms — Enter to turn on.",
            None => "",
        },
        Some(InfoRow::Leave) if info.pending() => "",
        Some(InfoRow::Leave) => "Leaving also removes the room and its history from this device.",
        Some(InfoRow::SettingsToggle) => {
            if info.settings_open {
                "Enter or ← to collapse room settings."
            } else {
                "Enter or → to expand room settings."
            }
        }
        Some(InfoRow::Setting(setting)) => {
            let editable = info.setting_editable(setting);
            match setting {
                RoomSetting::JoinRule => {
                    if let Some(why) = info.join_rule_locked() {
                        why
                    } else if editable {
                        "Enter to choose who can join, also through a space."
                    } else {
                        "Read-only: you do not have permission to change who can join."
                    }
                }
                RoomSetting::GuestAccess => match info.guests.value() {
                    Some(Err(why)) => return (why.clone(), Role::Muted),
                    Some(Ok(_)) | None if editable => {
                        "Enter to choose whether guests, who have no account of their own, may join."
                    }
                    Some(Ok(_)) | None => {
                        "Read-only: you do not have permission to change guest access."
                    }
                },
                RoomSetting::Directory => match info.listed.value() {
                    None => "Asking the server whether it lists this in its public directory…",
                    Some(Err(why)) => {
                        return (format!("{why} · Enter to ask again"), Role::Muted);
                    }
                    Some(Ok(true)) => {
                        "Enter or Space to take this off your homeserver's public directory."
                    }
                    Some(Ok(false)) if info.listing_doubtful() => {
                        "Enter to list this in the public directory. The server may refuse: most ask for a moderator."
                    }
                    Some(Ok(false)) => "Enter to list this in your homeserver's public directory.",
                },
                RoomSetting::History => {
                    if editable {
                        "Enter to choose who can read future message history."
                    } else {
                        "Read-only: you do not have permission to change history visibility."
                    }
                }
                RoomSetting::Encryption => {
                    if info.details.as_ref().and_then(|d| d.encrypted) == Some(true) {
                        "End-to-end encryption is on and cannot be turned off."
                    } else if editable {
                        "Enter to turn encryption on permanently (requires typing ENCRYPT)."
                    } else {
                        "Read-only: you do not have permission to enable encryption."
                    }
                }
                RoomSetting::Picture => {
                    if editable {
                        "Enter to set or remove the room picture."
                    } else {
                        "Read-only: you do not have permission to change the room picture."
                    }
                }
                RoomSetting::Addresses => {
                    if editable {
                        "Enter to manage main, alternate, and local room addresses."
                    } else {
                        "Enter to view addresses (read-only: you cannot edit room addresses)."
                    }
                }
                RoomSetting::Direct => {
                    "Enter or Space to mark or unmark this room as a direct chat."
                }
                RoomSetting::Permissions => {
                    if editable {
                        "Enter to change who can send, invite, kick, ban, redact, and edit."
                    } else {
                        "Enter to view who can send, invite, kick, ban, redact, and edit."
                    }
                }
                RoomSetting::Upgrade => match info.upgrade_refused() {
                    None if editable => {
                        "Enter to move this room to a new room of the server's current version."
                    }
                    None => "",
                    Some(crate::manage::NO_UPGRADE_RIGHTS) => {
                        "Read-only: you do not have permission to upgrade this room."
                    }
                    Some(why) => why,
                },
            }
        }
        Some(row @ InfoRow::KnockRequest(_)) => match info.knock_request(row) {
            Some(req) => return (knock_hint(req, touch), Role::Muted),
            None => "",
        },
        Some(row @ InfoRow::Member(_)) => match info.member(row) {
            Some(member) if member.own => {
                if member.role_editable {
                    "Alt-R: change your role"
                } else {
                    "This is you."
                }
            }
            Some(member) if member.banned => {
                if member.unbannable {
                    "Del: unban · Alt-I: ignore/unignore"
                } else {
                    "Alt-I: ignore/unignore"
                }
            }
            Some(member) => {
                return (member_hint(member), Role::Muted);
            }
            None => "",
        },
        None => "",
    };
    (text.to_owned(), Role::Muted)
}

fn child_hint(child: &SpaceChild, joined: bool, can_edit: bool) -> String {
    let mut parts = vec![if joined {
        "Enter: open"
    } else {
        "Enter: preview and join"
    }];
    if can_edit {
        parts.push(if child.suggested {
            "Space: not suggested"
        } else {
            "Space: suggested"
        });
        parts.push("Del: remove from the space");
    }
    parts.join(" · ")
}

fn member_hint(member: &RoomMember) -> String {
    let mut parts = vec!["Enter: user info"];
    if member.role_editable {
        parts.push("Alt-R: role");
    }
    if member.bannable {
        parts.push("Alt-B: ban");
    }
    parts.push("Alt-I: ignore/unignore");
    if member.removable {
        parts.push("Del: remove");
    }
    parts.join(" · ")
}

fn knock_hint(req: &RoomKnockRequest, touch: bool) -> String {
    let mut parts = Vec::new();
    if touch {
        if req.acceptable {
            parts.push("accept");
        }
        if req.declinable {
            parts.push("decline");
        }
        if req.bannable {
            parts.push("ban");
        }
        return if parts.is_empty() {
            String::new()
        } else {
            format!("Tap {}", parts.join(" / "))
        };
    }
    if req.acceptable {
        parts.push("Enter: accept");
    }
    if req.declinable {
        parts.push("Del: decline");
    }
    if req.bannable {
        parts.push("Alt-B: decline & ban");
    }
    parts.join(" · ")
}

/// Draws one selectable row and registers what clicking it does. Returns where the
/// text cursor belongs if the row is being typed into.
#[expect(clippy::too_many_arguments)]
fn info_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    info: &mut InfoPopup,
    rect: Rect,
    index: usize,
    row: InfoRow,
    selected: bool,
    busy: bool,
) -> Option<Position> {
    let marker = Span::styled(
        if selected { "› " } else { "  " },
        theme.style(Role::TitleFocused),
    );
    let label_style = if selected {
        theme.style(Role::TitleFocused)
    } else {
        theme.style(Role::Text)
    };
    let finish = |frame: &mut Frame, spans: Vec<Span<'static>>| {
        crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    };

    if let Some(req) = info.knock_request(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        knock_row(
            frame,
            app,
            theme,
            req,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    if let Some(child) = info.child(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        let can_edit = info.can_edit_children();
        child_row(
            frame,
            app,
            theme,
            child,
            can_edit,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    if let Some(pack) = info.image_pack(row) {
        app.hits.add(rect, hit(Click::Row(index)));
        let clean_name = sanitize_line(&pack.name);
        let (status, role) = if pack.is_enabled_globally {
            ("● all rooms", Role::StatusOk)
        } else if info.space {
            ("○ this space", Role::Muted)
        } else {
            ("○ this room", Role::Muted)
        };
        let room = (rect.width as usize).saturating_sub(2);
        let status_w = width(status);
        let name_space = room.saturating_sub(status_w + 1);
        let name = truncate(&clean_name, name_space);
        let pad = room.saturating_sub(width(&name) + status_w);
        finish(
            frame,
            vec![
                marker,
                Span::styled(name, label_style),
                Span::raw(" ".repeat(pad)),
                Span::styled(truncate(status, room), theme.style(role)),
            ],
        );
        return None;
    }

    if let Some(member) = info.member(row) {
        app.hits.add(rect, hit(Click::Select(index)));
        member_row(
            frame,
            app,
            theme,
            member,
            rect,
            marker,
            label_style,
            selected && !busy,
        );
        return None;
    }

    // Name or topic while it is typed: the whole row is the input.
    if let Some((typed_in, text)) = info.on_top.field_mut()
        && typed_in == row
    {
        let label = row.edit_label();
        let value_x = rect.x + 2 + ACTION_LABEL as u16;
        let space = (rect.width as usize).saturating_sub(2 + ACTION_LABEL + 1);
        let view = text.view(space, false);
        let x = (value_x + view.cursor_col as u16).min(rect.right().saturating_sub(1));
        let rest = "_".repeat(space.saturating_sub(width(&view.text)));
        finish(
            frame,
            vec![
                marker,
                Span::styled(format!("{label:<ACTION_LABEL$}"), label_style),
                Span::raw(view.text),
                Span::styled(rest, theme.style(Role::Border)),
            ],
        );
        app.hits.add(
            Rect::new(rect.x, rect.y, value_x.saturating_sub(rect.x), 1),
            HitId::InputLabel(InputTarget::InfoEdit(row)),
        );
        app.hits.add(
            Rect::new(value_x, rect.y, rect.right().saturating_sub(value_x), 1),
            HitId::Input(InputTarget::InfoEdit(row)),
        );
        return Some(Position::new(x, rect.y));
    }

    if row == InfoRow::SettingsToggle {
        let arrow = if info.settings_open { "▾" } else { "▸" };
        let style = if selected {
            theme.style(Role::TitleFocused).add_modifier(Modifier::BOLD)
        } else {
            theme.style(Role::SidebarSection)
        };
        let label = format!("{arrow} Room settings");
        let space = (rect.width as usize).saturating_sub(2);
        finish(
            frame,
            vec![marker, Span::styled(truncate(&label, space), style)],
        );
        app.hits.add(rect, hit(Click::Row(index)));
        return None;
    }

    if row == InfoRow::Notify {
        let level = info.details.as_ref().and_then(|d| d.notify);
        let text = level.map_or("", notify_label);
        let (shown_label, shown_text) =
            notify_row_parts(rect.width as usize, "Notifications", text);
        let arrow = theme.style(Role::StatusKey);
        let left_x = rect.x + 2 + width(&shown_label) as u16;
        let right_x = left_x + 2 + width(&shown_text) as u16;
        app.hits.add(rect, hit(Click::Row(index)));
        if right_x + 2 <= rect.right() {
            let (left_hit, right_hit) = if app.key_bar {
                // On phones, widen `◂` across the blank gap left of it (keeping
                // `Click::Row` for the label) and `▸` to the border: over the popup's
                // one column of padding too, which was a dead cell (OnePlus round).
                let label_end = rect.x + 2 + width(shown_label.trim_end()) as u16;
                let left_hit_x = label_end.min(left_x);
                (
                    Rect::new(
                        left_hit_x,
                        rect.y,
                        (left_x + 2).saturating_sub(left_hit_x),
                        1,
                    ),
                    Rect::new(
                        right_x,
                        rect.y,
                        (rect.right() + 1).saturating_sub(right_x),
                        1,
                    ),
                )
            } else {
                (
                    Rect::new(left_x, rect.y, 2, 1),
                    Rect::new(right_x, rect.y, 2, 1),
                )
            };
            app.hits.add(left_hit, hit(Click::Step(index, -1)));
            app.hits.add(right_hit, hit(Click::Step(index, 1)));
        }
        finish(
            frame,
            vec![
                marker,
                Span::styled(shown_label, label_style),
                Span::styled("◂ ", arrow),
                Span::styled(shown_text, theme.style(Role::Text)),
                Span::styled(" ▸", arrow),
            ],
        );
        return None;
    }

    let (label, label_style) = match row {
        InfoRow::Favourite => ("Favourite", label_style),
        InfoRow::LowPriority => ("Low priority", label_style),
        InfoRow::Notify => ("Notifications", label_style),
        InfoRow::Pinned => ("Pinned messages", label_style),
        InfoRow::Gallery => ("Media and files", label_style),
        InfoRow::Name => ("Rename…", label_style),
        InfoRow::Topic => ("Change topic…", label_style),
        InfoRow::Invite => ("Invite someone…", label_style),
        InfoRow::OwnName => ("Name in room…", label_style),
        InfoRow::AddToSpace => ("Add to a space…", label_style),
        InfoRow::RemoveFromSpace => ("Remove from space", label_style),
        InfoRow::AddChild => ("Add a room…", label_style),
        InfoRow::Leave => (info.leave_label(), theme.style(Role::Error)),
        InfoRow::Setting(setting) => (
            match setting {
                RoomSetting::JoinRule => "  Who can join",
                RoomSetting::GuestAccess => "  Guest access",
                RoomSetting::Directory => "  Room directory",
                RoomSetting::History => "  History",
                RoomSetting::Encryption => "  Encryption",
                RoomSetting::Picture => "  Room picture",
                RoomSetting::Addresses => "  Addresses",
                RoomSetting::Direct => "  Direct chat",
                RoomSetting::Permissions => "  Permissions",
                RoomSetting::Upgrade => "  Upgrade room…",
            },
            label_style,
        ),
        InfoRow::SettingsToggle
        | InfoRow::KnockRequest(_)
        | InfoRow::ImagePack(_)
        | InfoRow::Member(_)
        | InfoRow::Child(_) => ("", label_style),
    };
    let mut spans = vec![
        marker,
        Span::styled(format!("{label:<ACTION_LABEL$}"), label_style),
    ];
    app.hits.add(rect, hit(Click::Row(index)));
    let space = (rect.width as usize).saturating_sub(2 + ACTION_LABEL);
    match row {
        InfoRow::RemoveFromSpace => {
            if let Some(in_space) = &info.in_space {
                // A space we may not change says so on the row, as "Add a room…" does.
                let (tag, role) = if in_space.can_edit {
                    ("", Role::Text)
                } else {
                    (" (read-only)", Role::Muted)
                };
                let name = truncate(&in_space.name, space.saturating_sub(width(tag)));
                spans.push(Span::styled(name, theme.style(role)));
                spans.push(Span::styled(truncate(tag, space), theme.style(Role::Muted)));
            }
        }
        InfoRow::AddChild if !info.can_edit_children() => {
            spans.push(Span::styled(
                truncate("(read-only)", space),
                theme.style(Role::Muted),
            ));
        }
        InfoRow::OwnName => {
            let name = info
                .details
                .as_ref()
                .and_then(|d| d.own_display_name.as_deref())
                .map(sanitize_line)
                .filter(|s| !s.is_empty());
            match name {
                Some(name) => spans.push(Span::styled(
                    truncate(&name, space),
                    theme.style(Role::Text),
                )),
                None => spans.push(Span::styled(
                    truncate("default", space),
                    theme.style(Role::Muted),
                )),
            }
        }
        InfoRow::Setting(setting) => {
            if let Some(details) = &info.details {
                let editable = info.setting_editable(setting);
                let (value, role) = match setting {
                    RoomSetting::JoinRule => {
                        let mut base = details
                            .join_rule
                            .map_or("unknown", |r| r.label())
                            .to_owned();
                        let mut tail = String::new();
                        if details.join_rule.is_some_and(RoomJoinRule::through_spaces)
                            && let Some((spaces, more)) = allowed_spaces(&details.allow)
                        {
                            base = format!("{base} · {spaces}");
                            tail = more;
                        }
                        if !editable {
                            tail.push_str(" (read-only)");
                        }
                        // The names give way, not how many more there are, nor that it
                        // can't be changed.
                        let base = truncate(&base, space.saturating_sub(width(&tail)));
                        let role = if editable { Role::Text } else { Role::Muted };
                        (format!("{base}{tail}"), role)
                    }
                    RoomSetting::GuestAccess => {
                        let base = match info.guests.value() {
                            None => "checking…",
                            Some(Err(_)) => "could not be read",
                            Some(Ok(access)) => access.label(),
                        };
                        if !editable {
                            (format!("{base} (read-only)"), Role::Muted)
                        } else if info.guests.known().is_some() {
                            (base.to_owned(), Role::Text)
                        } else {
                            (base.to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Directory => match info.listed.value() {
                        None => ("checking…".to_owned(), Role::Muted),
                        Some(Err(_)) => ("could not be read".to_owned(), Role::Muted),
                        Some(Ok(true)) => ("● listed".to_owned(), Role::StatusOk),
                        Some(Ok(false)) => ("○ not listed".to_owned(), Role::Muted),
                    },
                    RoomSetting::History => {
                        let base = details.history_visibility.map_or("unknown", |h| h.label());
                        if editable {
                            (base.to_owned(), Role::Text)
                        } else {
                            (format!("{base} (read-only)"), Role::Muted)
                        }
                    }
                    RoomSetting::Encryption => match details.encrypted {
                        Some(true) => ("on · cannot be turned off".to_owned(), Role::StatusOk),
                        Some(false) if editable => ("off · turn on…".to_owned(), Role::Text),
                        Some(false) => ("off (read-only)".to_owned(), Role::Muted),
                        None => ("unknown (read-only)".to_owned(), Role::Muted),
                    },
                    RoomSetting::Picture => {
                        let base = if details.avatar_url.is_some() {
                            "set"
                        } else {
                            "none"
                        };
                        if editable {
                            let role = if details.avatar_url.is_some() {
                                Role::Text
                            } else {
                                Role::Muted
                            };
                            (format!("{base}…"), role)
                        } else {
                            (format!("{base} (read-only)"), Role::Muted)
                        }
                    }
                    RoomSetting::Addresses => {
                        let entries = address_entries(details);
                        let base = if let Some(main) = &details.canonical_alias {
                            let extra = entries.len().saturating_sub(1);
                            if extra > 0 {
                                format!("{main} (+{extra})")
                            } else {
                                main.clone()
                            }
                        } else if !entries.is_empty() {
                            format!("{} unpublished", entries.len())
                        } else {
                            "none".to_owned()
                        };
                        if !editable {
                            (format!("{base} (read-only)"), Role::Muted)
                        } else if entries.is_empty() {
                            (base, Role::Muted)
                        } else {
                            (base, Role::Text)
                        }
                    }
                    RoomSetting::Direct => {
                        if details.direct {
                            ("● yes".to_owned(), Role::StatusOk)
                        } else {
                            ("○ no".to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Permissions => {
                        if editable {
                            ("edit…".to_owned(), Role::Text)
                        } else {
                            ("view (read-only)".to_owned(), Role::Muted)
                        }
                    }
                    RoomSetting::Upgrade => {
                        let version = details.version.as_deref().map_or_else(
                            || "version unknown".to_owned(),
                            |v| format!("version {v}"),
                        );
                        if details.tombstoned {
                            (format!("{version} · replaced"), Role::Muted)
                        } else if details.permissions_pending {
                            (format!("{version} (loading…)"), Role::Muted)
                        } else if editable {
                            (format!("{version} · upgrade…"), Role::Text)
                        } else if info.bridged && details.settings_power.can_upgrade {
                            (format!("{version} (bridged)"), Role::Muted)
                        } else {
                            (format!("{version} (read-only)"), Role::Muted)
                        }
                    }
                };
                spans.push(Span::styled(truncate(&value, space), theme.style(role)));
            }
        }
        InfoRow::Favourite | InfoRow::LowPriority => {
            let on = info.details.as_ref().map_or(
                if row == InfoRow::LowPriority {
                    info.kind == crate::model::RoomKind::LowPriority
                } else {
                    info.kind == crate::model::RoomKind::Favourite
                },
                |d| {
                    if row == InfoRow::LowPriority {
                        d.low_priority
                    } else {
                        d.favourite
                    }
                },
            );
            let (text, role) = if on {
                ("● on", Role::StatusOk)
            } else {
                ("○ off", Role::Muted)
            };
            spans.push(Span::styled(text, theme.style(role)));
        }
        InfoRow::Notify
        | InfoRow::Pinned
        | InfoRow::Gallery
        | InfoRow::Name
        | InfoRow::Topic
        | InfoRow::Invite
        | InfoRow::AddToSpace
        | InfoRow::Leave
        | InfoRow::KnockRequest(_)
        | InfoRow::AddChild
        | InfoRow::Child(_)
        | InfoRow::ImagePack(_)
        | InfoRow::SettingsToggle
        | InfoRow::Member(_) => {}
    }
    finish(frame, spans);
    None
}

/// Computes the padded label and displayed value text for `InfoRow::Notify` so both
/// `◂` and `▸` stay visible (and clickable) at narrow phone widths while preserving the
/// standard `ACTION_LABEL` column alignment on wide screens.
fn notify_row_parts(rect_width: usize, label: &str, text: &str) -> (String, String) {
    let row_avail = rect_width.saturating_sub(2);
    let label_w = width(label);
    let min_label_col = label_w + 1;
    let longest_val_w =
        4 + width(notify_label(crate::matrix::NotifyLevel::Mentions)).max(width(text));
    if min_label_col + longest_val_w <= row_avail {
        // Align across all three levels (`All messages`, `Mentions only`, `Muted`) so `◂`
        // does not jump horizontally when stepping through options.
        let label_col = row_avail
            .saturating_sub(longest_val_w)
            .clamp(min_label_col, ACTION_LABEL);
        return (format!("{label:<label_col$}"), text.to_owned());
    }
    let val_w = 4 + width(text);
    if min_label_col + val_w <= row_avail {
        return (format!("{label:<min_label_col$}"), text.to_owned());
    }
    if row_avail >= min_label_col + 5 {
        let budget = row_avail - min_label_col - 4;
        return (format!("{label:<min_label_col$}"), truncate(text, budget));
    }
    let value_budget = row_avail.saturating_sub(4).min(width(text));
    let label_budget = row_avail.saturating_sub(4 + value_budget);
    let trimmed = if label_budget >= 2 {
        format!("{} ", truncate(label, label_budget - 1))
    } else {
        truncate(label, label_budget)
    };
    let final_val_budget = row_avail.saturating_sub(width(&trimmed) + 4);
    (trimmed, truncate(text, final_val_budget))
}

/// A room of a space: its name (or id, where nobody could name it), what it is,
/// and on the selected row what can be done.
#[expect(clippy::too_many_arguments)]
fn child_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    child: &SpaceChild,
    can_edit: bool,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let joined = app.child_joined(child);
    let room = (rect.width as usize).saturating_sub(2);
    let mut tags = Vec::new();
    if child.space {
        tags.push("space");
    }
    if child.suggested {
        tags.push("suggested");
    }
    if !joined {
        tags.push("not joined");
    }
    let mut tag = tags.join(" · ");
    let mut buttons: Vec<(&str, Click)> = Vec::new();
    if with_buttons {
        buttons.push((
            if joined { " open " } else { " preview " },
            Click::ChildOpen,
        ));
        if can_edit {
            buttons.push((
                if child.suggested {
                    " unsuggest "
                } else {
                    " suggest "
                },
                Click::ChildSuggest,
            ));
            buttons.push((" remove ", Click::ChildRemove));
        }
    }
    let mut buttons_width: usize = buttons.iter().map(|(label, _)| width(label) + 1).sum();
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    // What does not fit gives way: first the tag next to the buttons, then the buttons.
    if buttons_width + tag_width + 12 > room {
        if buttons_width > 0 && buttons_width + 12 <= room {
            tag.clear();
        } else {
            buttons.clear();
            buttons_width = 0;
            if tag_width + 12 > room {
                tag.clear();
            }
        }
    }
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    let left = room.saturating_sub(tag_width + buttons_width);
    let (name, style) = if child.name.is_empty() {
        (sanitize_line(&child.room_id), theme.style(Role::Muted))
    } else {
        (sanitize_line(&child.name), name_style)
    };
    let name = fit(&name, left);
    let role = if child.suggested {
        Role::StatusKey
    } else {
        Role::Muted
    };
    let used = 2 + width(&name);
    let pad = (rect.width as usize).saturating_sub(used + width(&tag) + buttons_width);
    let spans = vec![
        marker,
        Span::styled(name, style),
        Span::raw(" ".repeat(pad)),
        Span::styled(tag, theme.style(role)),
    ];
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_width, &buttons);
}

#[expect(clippy::too_many_arguments)]
fn member_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    member: &RoomMember,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let ignored = app.is_user_ignored(&member.user_id);
    let room = (rect.width as usize).saturating_sub(2);
    // Right end: the role, "invited" or "ignored"; on the selected row what can be done.
    let mut tag = crate::manage::member_role_display(member.role, member.power_level).into_owned();
    if member.invited {
        tag = if tag.is_empty() {
            "invited".to_owned()
        } else {
            format!("{tag} · invited")
        };
    }
    if member.banned {
        tag = if tag.is_empty() {
            "banned".to_owned()
        } else {
            format!("{tag} · banned")
        };
    }
    if ignored {
        tag = if tag.is_empty() {
            "ignored".to_owned()
        } else {
            format!("{tag} · ignored")
        };
    }
    let mut buttons: Vec<(&str, Click)> = Vec::new();
    if with_buttons && !member.own {
        if !member.banned {
            buttons.push((" chat ", Click::MemberChat));
        }
        if member.role_editable {
            buttons.push((" role ", Click::MemberRole));
        }
        buttons.push((
            if ignored { " unignore " } else { " ignore " },
            Click::MemberIgnore,
        ));
        if member.bannable {
            buttons.push((" ban ", Click::MemberBan));
        }
        if member.removable {
            buttons.push((" remove ", Click::MemberRemove));
        }
        if member.unbannable {
            buttons.push((" unban ", Click::MemberUnban));
        }
    }
    if with_buttons && member.own && member.role_editable {
        buttons.push((" role ", Click::MemberRole));
    }
    let buttons_width: usize = buttons.iter().map(|(label, _)| width(label) + 1).sum();
    let mut buttons_width = buttons_width;
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    // What does not fit gives way: first the tag next to the buttons, then the buttons.
    if buttons_width + tag_width + 12 > room {
        if buttons_width > 0 && buttons_width + 12 <= room {
            tag.clear();
        } else {
            buttons.clear();
            buttons_width = 0;
            // Without buttons the tag may still be too much for a narrow row.
            if tag_width + 12 > room {
                tag.clear();
            }
        }
    }
    let tag_width = width(&tag) + usize::from(!tag.is_empty());
    let left = room.saturating_sub(tag_width + buttons_width);
    // The same on every row, whatever stands at its right end.
    let name_width = (room * 2 / 5).clamp(8, 26).min(left);
    let mut name = member.name.clone();
    if member.own {
        name.push_str(" (you)");
    }
    // Cut and padded by what they take on screen: names may hold wide characters.
    let name = format!("{} ", fit(&name, name_width.saturating_sub(1)));
    let id_width = left.saturating_sub(name_width);
    let id = fit(&member.user_id, id_width.saturating_sub(1));
    let used = 2 + width(&name) + width(&id);
    let mut spans = vec![
        marker,
        Span::styled(name, name_style),
        Span::styled(id, theme.style(Role::Muted)),
    ];
    let role = if ignored {
        Role::Error
    } else if member.role > crate::matrix::MemberRole::User {
        Role::StatusKey
    } else {
        Role::Muted
    };
    let pad = (rect.width as usize).saturating_sub(used + width(&tag) + buttons_width);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(tag, theme.style(role)));
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_width, &buttons);
}

fn knock_buttons(req: &RoomKnockRequest, short: bool) -> Vec<(&'static str, Click)> {
    let mut buttons = Vec::new();
    if req.acceptable {
        buttons.push((
            if short { "accept" } else { " accept " },
            Click::KnockAccept,
        ));
    }
    if req.declinable {
        buttons.push((
            if short { "decline" } else { " decline " },
            Click::KnockDecline,
        ));
    }
    if req.bannable {
        buttons.push((if short { "ban" } else { " ban " }, Click::KnockBan));
    }
    buttons
}

fn buttons_width(buttons: &[(&str, Click)]) -> usize {
    buttons.iter().map(|(label, _)| width(label) + 1).sum()
}

fn knock_id_and_reason(
    clean_id: &str,
    clean_reason: Option<&str>,
    room: usize,
    buttons_w: usize,
) -> (String, String, bool) {
    let left = room.saturating_sub(buttons_w);
    let name_width = (room * 2 / 5).clamp(8, 22).min(left);
    let rest_w = left.saturating_sub(name_width);
    if let Some(reason) = clean_reason.filter(|r| !r.is_empty())
        && rest_w > 12
    {
        let id_cap = (width(clean_id) + 2).min(rest_w / 2).max(8);
        let id_str = format!("{} ", fit(clean_id, id_cap.saturating_sub(1)));
        let r_space = rest_w.saturating_sub(width(&id_str));
        let inline = format!("· {reason}");
        if r_space >= width(&inline) {
            return (id_str, inline, true);
        }
    }
    (
        fit(clean_id, rest_w.saturating_sub(1)),
        String::new(),
        false,
    )
}

#[expect(clippy::too_many_arguments)]
fn knock_row(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    req: &RoomKnockRequest,
    rect: Rect,
    marker: Span<'static>,
    name_style: ratatui::style::Style,
    with_buttons: bool,
) {
    let room = (rect.width as usize).saturating_sub(2);
    let mut buttons = if with_buttons {
        knock_buttons(req, false)
    } else {
        Vec::new()
    };
    let mut buttons_w = buttons_width(&buttons);
    if buttons_w + 12 > room {
        buttons.clear();
        buttons_w = 0;
    }
    let left = room.saturating_sub(buttons_w);
    let name_width = (room * 2 / 5).clamp(8, 22).min(left);
    let clean_name = sanitize_line(&req.name);
    let clean_id = sanitize_line(&req.user_id);
    let name = format!("{} ", fit(&clean_name, name_width.saturating_sub(1)));
    let clean_reason = bounded_knock_reason(req.reason.as_deref());
    let (id_part, reason_part, _) =
        knock_id_and_reason(&clean_id, clean_reason.as_deref(), room, buttons_w);
    let used = 2 + width(&name) + width(&id_part) + width(&reason_part);
    let mut spans = vec![
        marker,
        Span::styled(name, name_style),
        Span::styled(id_part, theme.style(Role::Muted)),
    ];
    if !reason_part.is_empty() {
        spans.push(Span::styled(reason_part, theme.style(Role::Text)));
    }
    let pad = (rect.width as usize).saturating_sub(used + buttons_w);
    if pad > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
    }
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
    draw_pill_buttons(frame, app, theme, rect, buttons_w, &buttons);
}

fn draw_pill_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    buttons_width: usize,
    buttons: &[(&str, Click)],
) {
    let mut x = rect
        .right()
        .saturating_sub(buttons_width as u16)
        .max(rect.x);
    for &(label, click) in buttons {
        let avail = rect.right().saturating_sub(x);
        if avail == 0 {
            break;
        }
        let w = (width(label) as u16).min(avail);
        let button_rect = Rect::new(x, rect.y, w, 1);
        let id = hit(click);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(label, w as usize),
                theme.style(Role::Pill),
            )),
            button_rect,
        );
        app.hits.add(button_rect, id);
        x = x.saturating_add(w).saturating_add(1);
    }
}

/// Rows of [`draw_ban_prompt`]: a line, a heading, the field.
pub(super) const BAN_PROMPT_ROWS: usize = 3;

/// Inline ban-reason prompt drawn on the last `rows` rows of `area` in Room Info and User
/// Info. In a low window the line above it goes first, then its heading: the field has the
/// focus.
#[expect(clippy::too_many_arguments)]
pub(super) fn draw_ban_prompt(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    rows: usize,
    prompt: &mut BanPrompt,
    reason_target: InputTarget,
    submit_hit: HitId,
) -> Option<Position> {
    let rows = (rows as u16).min(area.height);
    if rows == 0 {
        return None;
    }
    if rows >= 3 {
        prompt_rule(frame, theme, area, rows);
    }
    let input_y = area.bottom() - 1;
    if rows >= 2 {
        let at = Rect::new(area.x, input_y - 1, area.width, 1);
        let head = format!("Ban {} — Reason (optional):", sanitize_line(&prompt.name));
        frame.render_widget(
            Line::from(Span::styled(
                fit(&head, area.width as usize),
                theme.style(Role::Error).add_modifier(Modifier::BOLD),
            )),
            at,
        );
        // The heading and the "› " mark are the field's label.
        app.hits.add(at, HitId::InputLabel(reason_target));
    }
    let btn = " [Ban] ";
    let btn_w = width(btn) as u16;
    let field_w = area.width.saturating_sub(btn_w + 1);
    let max_cols = field_w.saturating_sub(2) as usize;
    let view = prompt.reason.view(max_cols, false);
    let field_text = if prompt.reason.is_empty() {
        Line::from(vec![
            Span::styled("› ", theme.style(Role::TitleFocused)),
            Span::styled("(optional)", theme.style(Role::Placeholder)),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", theme.style(Role::TitleFocused)),
            Span::styled(view.text, theme.style(Role::Text)),
        ])
    };
    crate::ui::draw_line(
        frame.buffer_mut(),
        Rect::new(area.x, input_y, field_w, 1),
        &field_text,
    );
    app.hits.add(
        Rect::new(area.x, input_y, 2.min(field_w), 1),
        HitId::InputLabel(reason_target),
    );
    app.hits.add(
        Rect::new(area.x + 2, input_y, field_w.saturating_sub(2), 1),
        HitId::Input(reason_target),
    );
    let cursor = Position::new(
        (area.x + 2 + view.cursor_col as u16).min(area.x + field_w.saturating_sub(1)),
        input_y,
    );
    let btn_rect = Rect::new(area.x + field_w + 1, input_y, btn_w, 1);
    let bstyle = theme.style(Role::Error).add_modifier(Modifier::BOLD);
    frame.render_widget(Line::from(Span::styled(btn, bstyle)), btn_rect);
    app.hits.add(btn_rect, submit_hit);
    Some(cursor)
}

/// The line between the list and a prompt on the last `rows` rows of `area`.
fn prompt_rule(frame: &mut Frame, theme: &Theme, area: Rect, rows: u16) {
    frame.render_widget(
        Line::from(Span::styled(
            "─".repeat(area.width as usize),
            theme.style(Role::Border),
        )),
        Rect::new(area.x, area.bottom() - rows, area.width, 1),
    );
}

/// The lines of the options of [`draw_role_chooser`] at `room` columns, each with the index
/// of its option: wrapped, so that choices never truncate on narrow screens.
fn role_lines(chooser: &RoleChooser, room: usize) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    for (index, &(level, label)) in chooser.options.iter().enumerate() {
        let prefix = if index == chooser.selected {
            "▸ "
        } else {
            "  "
        };
        let current_mark = if level == chooser.current_level {
            " (current)"
        } else {
            ""
        };
        let body = format!("{label} ({level}){current_mark}");
        lines.extend(
            super::wrap_choice(prefix, &body, room)
                .into_iter()
                .map(|(prefix, part)| (index, format!("{prefix}{part}"))),
        );
    }
    lines
}

/// The rows of [`draw_role_chooser`], from the last one up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RoleRows {
    /// Lines of the options.
    options: usize,
    /// Lines of what is asked.
    asked: usize,
    heading: bool,
    /// The line above them all.
    rule: bool,
}

impl RoleRows {
    /// The rows at `room` columns, `most` at most, which leaves one for the list behind them. In
    /// a low window the line above them goes first; then the options scroll, and the heading goes
    /// where the chosen one needs its row. `question` moves no option: whoever presses again finds
    /// each where it was. Its words stand above them, all of them, if need be in the row of the
    /// list, too; where there is no room for that, it is not there.
    pub(super) fn new(
        chooser: &RoleChooser,
        room: usize,
        most: usize,
        question: Option<&RoleQuestion>,
    ) -> Self {
        let lines = role_lines(chooser, room);
        let chosen = lines.iter().filter(|it| it.0 == chooser.selected).count();
        let all = 2 + lines.len();
        let rows = most.min(all);
        let rule = rows == all;
        let heading = rule || rows > chosen;
        let options = rows - usize::from(rule) - usize::from(heading);
        let quiet = Self {
            options,
            asked: 0,
            heading,
            rule,
        };
        let Some(question) = question else {
            return quiet;
        };
        let asked = question.lines.len();
        let with_the_list = most + usize::from(!question.is_heading);
        if options < chosen || options + asked > with_the_list {
            return quiet;
        }
        let left = most.saturating_sub(options + asked);
        let heading = left > 0 && !question.is_heading;
        Self {
            options,
            asked,
            heading,
            rule: left > usize::from(heading),
        }
    }

    pub(super) fn all(self) -> usize {
        self.options + self.asked + usize::from(self.heading) + usize::from(self.rule)
    }
}

/// Whom the window is about to do something to that nobody simply takes back: they get a role,
/// are removed, are not let in, or are to be banned.
pub(super) fn at_stake(app: &App, ban: Option<&BanPrompt>) -> Option<String> {
    match app.question() {
        Some(
            About::Raise { user_id, .. }
            | About::Row(Confirm::Remove(user_id) | Confirm::DeclineKnock(user_id)),
        ) => Some(user_id.clone()),
        _ => ban.map(|it| it.user_id.clone()),
    }
}

/// The columns that the title has in the frame of a window.
pub(super) fn title_room(rect: Rect) -> usize {
    // (The corners, and a space on either side.)
    usize::from(rect.width).saturating_sub(4)
}

/// The title of the window `what` while something is at stake for somebody: whom it is about
/// can be read there however few rows the window has. Two people can go by one name, so the
/// beginning of the ID stands beside it, but in the narrowest windows.
pub(super) fn title_naming(what: &str, name: &str, user_id: &str, room: usize) -> String {
    /// So much of a name and of an ID is left at least.
    const START: usize = 12;
    let (name, id) = (sanitize_line(name), sanitize_line(user_id));
    if crate::text::is_blank(&name) || name == id {
        let whole = format!("{what} · {id}");
        return if width(&whole) <= room {
            whole
        } else {
            truncate(&id, room)
        };
    }
    let id_start = width(&id).min(START);
    // (Three for the space and the brackets around the ID.)
    let name_start = width(&name).min(START);
    let left = room.checked_sub(id_start + 3);
    let Some(for_name) = left.filter(|left| *left >= name_start) else {
        return truncate(&name, room);
    };
    let name = truncate(&name, for_name);
    let whole = format!("{what} · {name}");
    let front = if width(&whole) <= for_name {
        whole
    } else {
        name
    };
    let id = truncate(&id, room - width(&front) - 3);
    format!("{front} ({id})")
}

/// What is asked in the list of roles before the chosen one is given.
pub(super) struct RoleQuestion {
    lines: Vec<String>,
    /// It takes the place of the heading.
    is_heading: bool,
}

impl RoleQuestion {
    /// The question that is open, at `room` columns. `None` where its keys have no room.
    pub(super) fn open(app: &App, room: usize) -> Option<Self> {
        match app.question() {
            Some(About::LastAdmin { .. }) => {
                // (The end of the line may be cut.)
                let keys = last_admin(app.key_bar);
                let line = fit(&format!("{keys} to demote yourself."), room);
                line.starts_with(keys).then(|| Self {
                    lines: vec![line],
                    is_heading: true,
                })
            }
            Some(About::Raise {
                level, for_good, ..
            }) => {
                let words = raise_words(*level, *for_good, app.key_bar);
                Some(Self {
                    lines: wrap_words(&words, room),
                    is_heading: false,
                })
            }
            _ => None,
        }
    }
}

/// What is asked before somebody else gets a role that makes them an admin, or that we cannot
/// take back; it says so only where that is so.
pub(super) fn raise_words(level: i64, for_good: bool, touch: bool) -> String {
    let again = if touch { "Tap" } else { "Press Enter" };
    let what = match level {
        100.. => "make them an admin",
        50 => "make them a moderator",
        _ => "give them this role",
    };
    let for_good = if for_good {
        " You cannot take this back."
    } else {
        ""
    };
    format!("{again} again to {what}.{for_good}")
}

/// What is asked before the last admin gives it up; the end of the line may be cut.
pub(super) fn last_admin(touch: bool) -> &'static str {
    if touch {
        "Last admin! Tap again"
    } else {
        "Last admin! Press Enter again"
    }
}

/// Inline role picker drawn on the last rows of `area` in Room Info and User Info, with what is
/// asked above the options. Without the rows for it it is not asked: whoever answers has read
/// it, and sees what they choose.
pub(super) fn draw_role_chooser(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    rows: RoleRows,
    chooser: &mut RoleChooser,
    option_hit: impl Fn(usize) -> HitId,
) {
    let room = area.width as usize;
    let lines = role_lines(chooser, room);
    let shown = rows.options;
    let chosen = lines
        .iter()
        .filter(|(index, _)| *index == chooser.selected)
        .count();
    if rows.rule {
        prompt_rule(frame, theme, area, rows.all() as u16);
    }
    let mut above = Vec::new();
    if rows.heading {
        let head = format!("Change role for {}", sanitize_line(&chooser.name));
        above.push((fit(&head, room), Role::TitleFocused));
    }
    if rows.asked > 0
        && let Some(question) = RoleQuestion::open(app, room)
    {
        app.question_is_shown();
        above.extend(question.lines.into_iter().map(|line| (line, Role::Error)));
    }
    let top = area.bottom() - shown as u16;
    for ((words, role), y) in above.iter().rev().zip((area.y..top).rev()) {
        let style = theme.style(*role).add_modifier(Modifier::BOLD);
        frame.render_widget(
            Line::from(Span::styled(words.as_str(), style)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
    let first = lines
        .iter()
        .position(|(index, _)| *index == chooser.selected)
        .unwrap_or(0);
    chooser.scroll = scroll::to_show(chooser.scroll, first..first + chosen, shown, lines.len());
    let lines = lines.into_iter().skip(chooser.scroll).take(shown);
    for ((index, line), y) in lines.zip(top..) {
        let style = if index == chooser.selected {
            theme.style(Role::Pill)
        } else {
            theme.style(Role::Text)
        };
        let r = Rect::new(area.x, y, area.width, 1);
        frame.buffer_mut().set_style(r, style);
        frame.render_widget(Line::from(Span::styled(line, style)), r);
        app.hits.add(r, option_hit(index));
    }
}

/// The spaces a join rule lets the members of in, for one line: the first two by name,
/// and apart from them how many more there are.
fn allowed_spaces(allow: &RoomAllow) -> Option<(String, String)> {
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

fn draw_setting_subview(frame: &mut Frame, app: &mut App, area: Rect, info: &mut InfoPopup) {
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
        .map(|opt| super::wrap_choice("▸ ", &body_of(opt), est_room).len())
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
        for (line_prefix, part) in super::wrap_choice(prefix, &body_of(opt), room) {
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

fn tight_pills_width(pills: &[(&str, Click)]) -> usize {
    if pills.is_empty() {
        0
    } else {
        pills.iter().map(|(l, _)| width(l)).sum::<usize>() + pills.len() - 1
    }
}

/// The end of the question before an address goes, by itself where the whole has no room.
pub(super) const SHORT_CONFIRM: &str = "Del or click again to confirm.";
const SHORT_CONFIRM_TOUCH: &str = "Tap again to confirm.";

pub(super) fn short_confirm(touch: bool) -> &'static str {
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

fn draw_slot_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    focus: usize,
    busy: bool,
    buttons: &[(usize, &str)],
) {
    let needed_wide: usize =
        buttons.iter().map(|(_, l)| width(l)).sum::<usize>() + buttons.len().saturating_sub(1) * 2;
    let gap: u16 = if needed_wide <= rect.width as usize {
        2
    } else {
        1
    };
    let mut x = rect.x;
    for &(slot, label) in buttons {
        let w = width(label) as u16;
        if x + w > rect.right() {
            break;
        }
        let r = Rect::new(x, rect.y, w, 1);
        let id = hit(Click::SettingSlot(slot));
        let focused = focus == slot;
        button(frame, theme, r, label, focused);
        if !busy {
            app.hits.add(r, id);
        }
        x += w + gap;
    }
}

fn draw_subview_status(
    frame: &mut Frame,
    theme: &Theme,
    rect: Rect,
    busy: Option<&str>,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) {
    let (text, role) = if let Some(busy) = busy {
        (busy.to_owned(), Role::Muted)
    } else if let Some(err) = error {
        (sanitize_line(err), Role::Error)
    } else if let Some(ok) = notice {
        (sanitize_line(ok), Role::StatusOk)
    } else {
        (default_hint.to_owned(), Role::Muted)
    };
    frame.render_widget(
        Line::from(Span::styled(
            fit(&text, rect.width as usize),
            theme.style(role),
        )),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::question::About;
    use crate::matrix::{RoomDetails, RoomMember};
    use crate::modal::Modal;
    use crate::person::{Own, Person};

    /// However few rows the list of roles has: whoever is asked whether to give up the last
    /// admin reads the whole of the role they choose.
    #[test]
    fn the_last_admin_is_asked_beside_the_whole_of_the_role_they_choose() {
        const WIDTH: u16 = 30;
        let me = RoomMember {
            user_id: "@alice:example.org".into(),
            name: "Alice".into(),
            power_level: 100,
            own: true,
            ..RoomMember::default()
        };
        let own = Own {
            creator: true,
            level: 100,
            admins: 1,
        };
        let mut chooser = RoleChooser::new(&Person::from_member(&me, true), own);
        for (label, chosen) in [("Guard", 1), ("Guard of the house and all its rooms", 2)] {
            chooser.options = vec![(100, "Admin"), (50, label), (0, "Member")];
            chooser.selected = 1;
            let lines = role_lines(&chooser, WIDTH.into());
            let own: Vec<&String> = lines
                .iter()
                .filter(|it| it.0 == 1)
                .map(|it| &it.1)
                .collect();
            assert_eq!(own.len(), chosen);
            let mut asked = Vec::new();
            for rows in 0..=8 {
                let mut app = App::demo();
                let mut info =
                    InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
                info.on_top = OnTop::Roles(chooser.clone());
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
                app.set_window_asks(Some(About::LastAdmin {
                    user_id: me.user_id.clone(),
                    level: 50,
                }));
                let mut terminal = Terminal::new(TestBackend::new(WIDTH, 10)).unwrap();
                let theme = app.theme.clone();
                let mut list = chooser.clone();
                let hit = HitId::UserInfoRoleOption;
                terminal
                    .draw(|frame| {
                        let area = frame.area();
                        let question = RoleQuestion::open(&app, WIDTH.into());
                        let rows = RoleRows::new(&list, WIDTH.into(), rows, question.as_ref());
                        draw_role_chooser(frame, &mut app, &theme, area, rows, &mut list, hit);
                    })
                    .unwrap();
                app.question_frame_done();
                if app.question().is_none() {
                    continue;
                }
                asked.push(rows);
                let text = terminal.backend().to_string();
                assert!(text.contains(last_admin(false)), "{rows}\n{text}");
                for line in &own {
                    assert!(text.contains(line.as_str()), "{rows}\n{text}");
                }
            }
            assert_eq!(asked, (chosen + 1..=8).collect::<Vec<_>>(), "{label}");
        }
    }

    /// The name comes first, then the beginning of the ID, then which window it is: each as far as
    /// the columns go, and never more of them than there are.
    #[test]
    fn a_title_names_somebody_in_any_number_of_columns() {
        let title =
            |name: &str, room: usize| title_naming("Room info", name, "@bob:example.org", room);
        for (name, room, expected) in [
            ("Bob", 80, "Room info · Bob (@bob:example.org)"),
            ("Bob", 34, "Room info · Bob (@bob:example.org)"),
            ("Bob", 33, "Room info · Bob (@bob:example.o…)"),
            ("Bob", 30, "Room info · Bob (@bob:exampl…)"),
            ("Bob", 29, "Bob (@bob:example.org)"),
            ("Bob", 18, "Bob (@bob:exampl…)"),
            ("Bob", 17, "Bob"),
            ("Bob", 2, "B…"),
            (
                "Bob of the seven rivers",
                30,
                "Bob of the sev… (@bob:exampl…)",
            ),
            ("Bob of the seven rivers", 20, "Bob of the seven ri…"),
            ("", 30, "Room info · @bob:example.org"),
            ("", 20, "@bob:example.org"),
            ("@bob:example.org", 80, "Room info · @bob:example.org"),
        ] {
            assert_eq!(title(name, room), expected, "{name:?} {room}");
        }
        for name in [
            "Bob",
            "",
            "日本語のとても長い名前です",
            "B\u{202e}ob\tof\nthe rats",
        ] {
            for room in 0..90 {
                let title = title(name, room);
                assert!(width(&title) <= room, "{name:?} {room}: {title}");
                assert!(!title.contains(['\u{202e}', '\n', '\t']), "{room}");
            }
        }
    }

    /// However many rows there are, and however long a role is: the question moves no role, and
    /// it is there with all of its words beside the whole of the chosen one, or not at all.
    #[test]
    fn what_a_role_asks_moves_none_and_is_whole_or_not_there() {
        let who = RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            ..RoomMember::default()
        };
        let own = Own {
            creator: false,
            level: 100,
            admins: 1,
        };
        let mut chooser = RoleChooser::new(&Person::from_member(&who, false), own);
        let mut seen = [0; 2];
        for label in [
            "Moderator",
            "Moderator of the house and all of its many rooms",
        ] {
            chooser.options = vec![(100, "Admin"), (50, label), (0, "Default")];
            for (selected, room, for_good) in (0..3)
                .flat_map(|it| (12..=80).map(move |room| (it, room)))
                .flat_map(|(it, room)| [false, true].map(|for_good| (it, room, for_good)))
            {
                chooser.selected = selected;
                let lines = role_lines(&chooser, room);
                let chosen = lines.iter().filter(|it| it.0 == selected).count();
                let question = RoleQuestion {
                    lines: wrap_words(&raise_words(100, for_good, false), room),
                    is_heading: false,
                };
                let words = question.lines.len();
                for most in 0..=12 {
                    let at = format!("{label} {selected}, {room} columns, {most} rows, {words}");
                    let quiet = RoleRows::new(&chooser, room, most, None);
                    let asks = RoleRows::new(&chooser, room, most, Some(&question));
                    assert!(quiet.all() <= most, "{at}: {quiet:?}");
                    assert!(asks.all() <= most + 1, "{at}: {asks:?}");
                    assert_eq!(asks.options, quiet.options, "{at}");
                    let has_room = quiet.options >= chosen && quiet.options + words <= most + 1;
                    assert_eq!(asks.asked, if has_room { words } else { 0 }, "{at}");
                    if !has_room {
                        assert_eq!(asks, quiet, "{at}");
                    }
                    seen[usize::from(has_room)] += 1;
                }
            }
        }
        assert!(seen.iter().all(|it| *it > 100), "{seen:?}");
    }

    /// A newline or a tab in a hint ends a word as a space does, and no blank line and no
    /// orphan comes of it.
    #[test]
    fn a_hint_is_wrapped_at_its_words_whatever_stands_between_them() {
        assert_eq!(
            wrap_words("one\ttwo\nthree  four", 9),
            ["one two", "three", "four"]
        );
        assert_eq!(
            wrap_words("\n one\ttwo\r\n\nthree four\n", 40),
            ["one two three four"]
        );
        // What is wider than a line by itself is split, and what follows goes on its last.
        assert_eq!(
            wrap_words("ab abcdefghij\nc", 4),
            ["ab", "abcd", "efgh", "ij c"]
        );
        assert_eq!(wrap_words("", 9), [""]);
        assert_eq!(wrap_words("\t\n ", 9), [""]);
    }

    #[test]
    fn a_join_request_still_partly_in_sight_is_brought_back_by_a_resize() {
        let mut app = App::demo();
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.knock_requests = (0..30)
            .map(|i| RoomKnockRequest {
                user_id: format!("@k{i:02}:example.org"),
                name: format!("K{i:02}"),
                reason: Some("Let me in, please. ".repeat(20)),
                acceptable: true,
                declinable: true,
                bannable: true,
            })
            .collect();
        info.details = Some(details);
        info.selected = info
            .rows()
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(5)))
            .expect("knock row");
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let draw = |app: &mut App, height| {
            let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        };
        let popup = |app: &mut App| match &mut app.modal {
            Some(Modal::RoomInfo(info)) => (info.line, info.scroll),
            _ => panic!("closed"),
        };
        draw(&mut app, 24);
        let (first, last) = popup(&mut app).0.expect("drawn");
        assert!(last > first);
        // Scrolled by the wheel: its first line has left, the others are still there.
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.scroll = first + 1;
        }
        draw(&mut app, 24);
        assert_eq!(popup(&mut app).1, first + 1);
        draw(&mut app, 30);
        assert!(popup(&mut app).1 <= first);
    }

    /// Two names at most, and every other condition counted.
    #[test]
    fn the_spaces_of_a_join_rule_fit_one_line_and_none_is_left_out_unsaid() {
        let line = |names: &[Option<&str>], others| {
            allowed_spaces(&RoomAllow {
                spaces: names
                    .iter()
                    .enumerate()
                    .map(|(n, name)| crate::matrix::AllowedSpace {
                        id: format!("!hidden{n}:example.org"),
                        name: name.map(str::to_owned),
                    })
                    .collect(),
                others,
                locked: None,
            })
            .map(|(names, more)| format!("{names}{more}"))
        };
        assert_eq!(line(&[], 0), None);
        assert_eq!(line(&[], 1).as_deref(), Some("1 other condition"));
        assert_eq!(line(&[], 3).as_deref(), Some("3 other conditions"));
        assert_eq!(line(&[Some("A")], 0).as_deref(), Some("A"));
        assert_eq!(
            line(&[Some("A"), None], 0).as_deref(),
            Some("A, a space you are not in")
        );
        assert_eq!(
            line(&[None, None], 0).as_deref(),
            Some("a space you are not in (+1)")
        );
        assert_eq!(
            line(&[Some("A"), Some("B"), Some("C")], 2).as_deref(),
            Some("A, B (+3)")
        );
    }

    /// A question that is open can be read, on the last rows or right above its own row,
    /// which is in sight to be pressed again. It is withdrawn only where neither place has
    /// the rows for it.
    #[test]
    fn a_question_can_be_read_beside_its_row_at_every_size() {
        const WIDEST: u16 = 48;
        const HIGHEST: u16 = 8;
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let backend = TestBackend::new(WIDEST, HIGHEST);
        let mut terminal = Terminal::new(backend).unwrap();
        for prompt in [
            "Click again to start one, Esc to stay · no chat with Bob yet; they get an invitation",
            "Del again to remove, Esc to keep · Bob will be out of the room",
            "Confirm unignore, Esc to stay · Bob's messages will show again",
            "Enter again to leave, Esc to stay",
        ] {
            let keys = confirm_keys(prompt);
            for (room, height) in (8..=WIDEST).flat_map(|w| (2..=HIGHEST).map(move |h| (w, h))) {
                let rows = 0..height;
                for (row, blank) in rows.flat_map(|row| [(row, 0), (row, row.min(1))]) {
                    // What the list has below the row, from nothing to more than fits.
                    for below in [0, 1, 2, 3, 9] {
                        let stay = Stay {
                            row,
                            first: if blank > 0 { 0 } else { 3 },
                            blank,
                        };
                        let line = stay.first + usize::from(row - blank);
                        let total = line + 1 + below;
                        let at = format!("{room}x{height}, {stay:?} of {total}, {prompt}");
                        let list = (line, stay.first, total);
                        let Some((stayed, words)) =
                            ask(prompt, room.into(), height, Some(stay), list)
                        else {
                            let needed = wrap_words(keys, room.into()).len();
                            let side = usize::from(row.max(height - row - 1));
                            assert!(needed + 1 > side.min(MOST_HINT_ROWS), "withdrawn: {at}");
                            continue;
                        };
                        assert_eq!(stayed, stay, "{at}");
                        assert!(usize::from(row) < words.listed, "{at}");
                        let on = words.rows();
                        assert!(on.end == height || on.end == row, "a gap: {on:?}, {at}");
                        assert!(!on.contains(&row), "covered: {on:?}, {at}");
                        // Above its row, the sign stands wherever the list goes on.
                        if on.end == row && words.listed < usize::from(height) {
                            let shown = stay.first + words.listed - usize::from(blank);
                            assert_eq!(words.more, more_after(shown, total), "{at}");
                        }
                        let inner = Rect::new(0, 0, room, height);
                        let drawn = terminal
                            .draw(|frame| draw_words(frame, &theme, inner, &words, Role::Error))
                            .unwrap();
                        let text: Vec<String> = on
                            .map(|y| (0..room).map(|x| drawn.buffer[(x, y)].symbol()).collect())
                            .collect();
                        let text = text.join(" ");
                        let text: Vec<&str> = text.split_whitespace().collect();
                        let read = text.join(" ");
                        assert!(read.starts_with(keys), "{read:?}, {at}");
                    }
                }
            }
        }
    }

    #[test]
    fn retention_duration_formats_units_and_composites() {
        assert_eq!(format_retention_duration(Duration::ZERO), "0 seconds");
        assert_eq!(
            format_retention_duration(Duration::from_millis(500)),
            "0 seconds"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(1)),
            "1 second"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(45)),
            "45 seconds"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(60)),
            "1 minute"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(120)),
            "2 minutes"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(3600)),
            "1 hour"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(7200)),
            "2 hours"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(86_400)),
            "1 day"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(7 * 86_400)),
            "7 days"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(365 * 86_400)),
            "1 year"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(2 * 365 * 86_400)),
            "2 years"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(400 * 86_400)),
            "400 days"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(86_400 + 12 * 3600)),
            "1 day 12 hours"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(2 * 3600 + 30 * 60)),
            "2 hours 30 minutes"
        );
        assert_eq!(
            format_retention_duration(Duration::from_secs(86_400 + 2 * 3600 + 30 * 60 + 5)),
            "1 day 2 hours"
        );
    }

    #[test]
    fn retention_wording_covers_all_combinations() {
        assert_eq!(
            format_retention(RoomRetention {
                min_lifetime: None,
                max_lifetime: None,
            }),
            None
        );
        assert_eq!(
            format_retention(RoomRetention {
                min_lifetime: Some(Duration::from_secs(86_400)),
                max_lifetime: None,
            })
            .as_deref(),
            Some("Messages kept for at least 1 day")
        );
        assert_eq!(
            format_retention(RoomRetention {
                min_lifetime: None,
                max_lifetime: Some(Duration::from_secs(30 * 86_400)),
            })
            .as_deref(),
            Some("Messages kept for up to 30 days")
        );
        assert_eq!(
            format_retention(RoomRetention {
                min_lifetime: Some(Duration::from_secs(7 * 86_400)),
                max_lifetime: Some(Duration::from_secs(7 * 86_400)),
            })
            .as_deref(),
            Some("Messages kept for 7 days")
        );
        assert_eq!(
            format_retention(RoomRetention {
                min_lifetime: Some(Duration::from_secs(86_400)),
                max_lifetime: Some(Duration::from_secs(365 * 86_400)),
            })
            .as_deref(),
            Some("Messages kept for 1 day to 1 year")
        );
    }

    fn render_info_inner_lines(
        details: RoomDetails,
        screen_w: u16,
        screen_h: u16,
    ) -> (usize, Vec<String>) {
        let mut app = App::demo();
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(details);
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(screen_w, screen_h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
        let buf = terminal.backend().buffer();
        let inner_w = overlay.width.saturating_sub(4) as usize;
        let lines = (overlay.y + 1..overlay.bottom().saturating_sub(1))
            .map(|y| {
                (overlay.x + 2..overlay.right().saturating_sub(2))
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        (inner_w, lines)
    }

    #[test]
    fn draw_info_shows_and_wraps_spaces_and_retention_without_truncating() {
        let (_, absent_lines) = render_info_inner_lines(
            RoomDetails {
                name: "rust".into(),
                joined: 3,
                ..RoomDetails::default()
            },
            80,
            30,
        );
        let absent = absent_lines.join("\n");
        assert!(!absent.contains("In spaces"), "{absent}");
        assert!(!absent.contains("Retention"), "{absent}");
        assert!(!absent.contains("Messages kept"), "{absent}");

        let details = RoomDetails {
            name: "rust".into(),
            joined: 3,
            in_spaces: vec![
                "Engineering".into(),
                "Rust Working Group".into(),
                "Platform Team".into(),
            ],
            retention: Some(RoomRetention {
                min_lifetime: Some(Duration::from_secs(7 * 86_400)),
                max_lifetime: Some(Duration::from_secs(365 * 86_400)),
            }),
            ..RoomDetails::default()
        };

        // Screen widths 36 and 41 (phone viewports) plus 42 and 47 (where `inner.width` is 36 and 41).
        for (screen_w, expected_inner_w) in [(36, 30), (41, 35), (42, 36), (47, 41)] {
            let (inner_w, inner_lines) = render_info_inner_lines(details.clone(), screen_w, 30);
            assert_eq!(inner_w, expected_inner_w);
            for row in &inner_lines {
                assert!(
                    width(row.trim_end()) <= inner_w,
                    "overflow at w={screen_w}: {row:?}"
                );
                if row.starts_with("In spaces")
                    || row.starts_with("Retention")
                    || row.starts_with("            ")
                {
                    assert!(!row.contains('…'), "truncated row at w={screen_w}: {row:?}");
                }
            }
            let joined = inner_lines
                .iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                joined.contains("In spaces   Engineering, Rust Working Group, Platform Team"),
                "w={screen_w}: {inner_lines:?}"
            );
            assert!(
                joined.contains("Retention   Messages kept for 7 days to 1 year"),
                "w={screen_w}: {inner_lines:?}"
            );
        }
    }

    #[test]
    fn draw_info_shows_image_packs_section_and_redacts_debug() {
        use crate::matrix::RoomImagePackInfo;

        let pack_off = RoomImagePackInfo {
            state_key: "secret_state_key".into(),
            name: "Room Cats".into(),
            emojis: 3,
            stickers: 2,
            is_enabled_globally: false,
        };
        let pack_on = RoomImagePackInfo {
            state_key: "secret_global_key".into(),
            name: "Global Rats".into(),
            emojis: 1,
            stickers: 4,
            is_enabled_globally: true,
        };
        let dbg = format!("{pack_off:?}");
        assert!(dbg.contains("emojis: 3"), "{dbg}");
        assert!(dbg.contains("stickers: 2"), "{dbg}");
        assert!(dbg.contains("is_enabled_globally: false"), "{dbg}");
        assert!(!dbg.contains("secret_state_key"), "{dbg}");
        assert!(!dbg.contains("Room Cats"), "{dbg}");

        let details = RoomDetails {
            name: "rust".into(),
            joined: 3,
            image_packs: vec![pack_off, pack_on],
            ..RoomDetails::default()
        };

        let mut app = App::demo();
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(details);
        info.select(InfoRow::ImagePack(0));
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(72, 34)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
        let buf = terminal.backend().buffer();
        let lines: Vec<String> = (overlay.y + 1..overlay.bottom().saturating_sub(1))
            .map(|y| {
                (overlay.x + 2..overlay.right().saturating_sub(2))
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let text = lines.join("\n");
        let packs_pos = text.find("Image packs").expect("Image packs heading");
        let settings_pos = text.find("Room settings").expect("Room settings row");
        assert!(packs_pos < settings_pos, "{text}");
        assert!(text.contains("Room Cats"), "{text}");
        assert!(text.contains("○ this room"), "{text}");
        assert!(text.contains("Global Rats"), "{text}");
        assert!(text.contains("● all rooms"), "{text}");
        assert!(
            text.contains("Use this pack in all rooms — Enter to turn on."),
            "{text}"
        );

        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.select(InfoRow::ImagePack(1));
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let text2: String = (overlay.y + 1..overlay.bottom().saturating_sub(1))
            .map(|y| {
                (overlay.x + 2..overlay.right().saturating_sub(2))
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text2.contains("Used in all rooms — Enter to use only here."),
            "{text2}"
        );
    }

    #[test]
    fn draw_info_notifications_row_keeps_both_arrows_and_hits_at_phone_widths() {
        use crate::matrix::NotifyLevel;
        // Desktop (80, key_bar=false) keeps exact 2-cell arrow hits; phone widths
        // (48 landscape, 41 portrait 15 px, 36 narrow, 27 at 23 px) widen `◂` across
        // the gap left of it and `▸` to the row's right edge while keeping `Click::Row`
        // for the label part.
        for (screen_w, phone, expect_full_mentions) in [
            (80u16, false, true),
            (48u16, true, true),
            (41u16, true, true),
            (36u16, true, false),
            (27u16, true, false),
        ] {
            let mut visual_left_cols = Vec::new();
            for level in [NotifyLevel::All, NotifyLevel::Mentions, NotifyLevel::Mute] {
                let mut app = App::demo();
                app.set_platform(crate::engine::Platform::Browser);
                app.set_key_bar(phone);
                let room = app.rooms[app.active].clone();
                let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
                info.details = Some(RoomDetails {
                    name: room.name.clone(),
                    joined: 3,
                    notify: Some(level),
                    ..RoomDetails::default()
                });
                let notify_idx = info
                    .rows()
                    .iter()
                    .position(|r| *r == InfoRow::Notify)
                    .expect("Notify row");
                info.select(InfoRow::Notify);
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
                let mut terminal = Terminal::new(TestBackend::new(screen_w, 30)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
                let buf = terminal.backend().buffer();
                let (row_y, notify_line) = (overlay.y + 1..overlay.bottom().saturating_sub(1))
                    .map(|y| {
                        let line = (overlay.x + 1..overlay.right().saturating_sub(1))
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>();
                        (y, line)
                    })
                    .find(|(_, l)| l.contains('◂'))
                    .unwrap_or_else(|| panic!("no ◂ row at width {screen_w} ({level:?})"));
                assert!(
                    notify_line.contains('◂') && notify_line.contains('▸'),
                    "width {screen_w} ({level:?}) lost an arrow: {notify_line:?}"
                );
                if expect_full_mentions && level == NotifyLevel::Mentions {
                    assert!(
                        notify_line.contains("◂ Mentions only ▸"),
                        "width {screen_w} should keep full '◂ Mentions only ▸': {notify_line:?}"
                    );
                }
                let row_hit = HitId::Do(Action::Manage(crate::manage::Click::Row(notify_idx)));
                let prev_hit =
                    HitId::Do(Action::Manage(crate::manage::Click::Step(notify_idx, -1)));
                let next_hit = HitId::Do(Action::Manage(crate::manage::Click::Step(notify_idx, 1)));
                let row_rect = app.hits.rect_of(row_hit).expect("Notify row hit");
                let step_prev = app
                    .hits
                    .rect_of(prev_hit)
                    .unwrap_or_else(|| panic!("width {screen_w} ({level:?}) missing prev hit"));
                let step_next = app
                    .hits
                    .rect_of(next_hit)
                    .unwrap_or_else(|| panic!("width {screen_w} ({level:?}) missing next hit"));
                assert_eq!(row_rect.y, row_y);
                assert_eq!(step_prev.y, row_y);
                assert_eq!(step_next.y, row_y);

                let arrow_left_x = (row_rect.x..row_rect.right())
                    .find(|&x| buf[(x, row_y)].symbol() == "◂")
                    .expect("◂ cell on row");
                let arrow_right_x = (row_rect.x..row_rect.right())
                    .find(|&x| buf[(x, row_y)].symbol() == "▸")
                    .expect("▸ cell on row");
                visual_left_cols.push(arrow_left_x);

                // Label stays `Click::Row` on every width.
                assert_eq!(
                    app.hits.at(row_rect.x + 2, row_y),
                    Some(row_hit),
                    "width {screen_w} ({level:?}) label must stay Click::Row"
                );
                if phone {
                    // `◂` extends left across the blank gap (without covering the label).
                    assert_eq!(step_prev.right(), arrow_left_x + 2);
                    assert!(
                        step_prev.x > row_rect.x + 2 && step_prev.x <= arrow_left_x,
                        "width {screen_w} ({level:?}): prev={step_prev:?}, row={row_rect:?}, arrow_left={arrow_left_x}"
                    );
                    assert_eq!(
                        app.hits.at(step_prev.x.saturating_sub(1), row_y),
                        Some(row_hit),
                        "width {screen_w} ({level:?}): last label cell must stay Click::Row"
                    );
                    assert_eq!(app.hits.at(step_prev.x, row_y), Some(prev_hit));
                    assert_eq!(app.hits.at(arrow_left_x, row_y), Some(prev_hit));
                    // `▸` extends right over the padding column to the border.
                    assert_eq!(step_next.x, arrow_right_x - 1);
                    assert_eq!(step_next.right(), row_rect.right() + 1);
                    assert_eq!(
                        buf[(step_next.right(), row_y)].symbol(),
                        "│",
                        "width {screen_w} ({level:?}): ▸ reaches the border, no dead cell"
                    );
                    assert_eq!(app.hits.at(row_rect.right() - 1, row_y), Some(next_hit));
                    assert_eq!(app.hits.at(row_rect.right(), row_y), Some(next_hit));
                    // On widths with a visible gap / trailing space, both targets widen > 2 cells.
                    if screen_w >= 41 && level == NotifyLevel::Mute {
                        assert!(
                            step_prev.width > 2 && step_next.width > 2,
                            "width {screen_w} ({level:?}) should widen both arrows: prev={step_prev:?} next={step_next:?}"
                        );
                    }
                } else {
                    assert_eq!(step_prev, Rect::new(arrow_left_x, row_y, 2, 1));
                    assert_eq!(step_next, Rect::new(arrow_right_x - 1, row_y, 2, 1));
                }
            }
            if expect_full_mentions {
                // `◂` stays at the same column across All / Mentions only / Muted.
                assert!(
                    visual_left_cols.windows(2).all(|w| w[0] == w[1]),
                    "width {screen_w} ◂ shifted across notify levels: {visual_left_cols:?}"
                );
            }
        }
    }

    fn render_setting_subview_with_info_error(
        details: RoomDetails,
        subview: SettingSubview,
        platform: crate::platform::Platform,
        (info_error, asks_to_delete): (Option<&str>, Option<&str>),
        screen_w: u16,
        screen_h: u16,
    ) -> (App, Rect, Vec<String>) {
        let mut app = App::demo();
        app.set_platform(platform);
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(details);
        info.on_top = OnTop::Page(subview);
        info.error = info_error.map(str::to_owned);
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        if let Some(address) = asks_to_delete {
            app.set_window_asks(Some(About::Address(address.to_owned())));
        }
        let mut terminal = Terminal::new(TestBackend::new(screen_w, screen_h)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let overlay = app
            .hits
            .last_rect_of(HitId::Overlay)
            .unwrap_or_else(|| panic!("missing overlay at {screen_w}x{screen_h}"));
        let buf = terminal.backend().buffer();
        let inner = Rect::new(
            overlay.x + 2,
            overlay.y + 1,
            overlay.width.saturating_sub(4),
            overlay.height.saturating_sub(2),
        );
        let lines = (inner.y..inner.bottom())
            .map(|y| {
                (inner.x..inner.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        (app, inner, lines)
    }

    fn render_setting_subview(
        details: RoomDetails,
        subview: SettingSubview,
        platform: crate::platform::Platform,
        screen_w: u16,
        screen_h: u16,
    ) -> (App, Rect, Vec<String>) {
        let says = (None, None);
        render_setting_subview_with_info_error(details, subview, platform, says, screen_w, screen_h)
    }

    fn assert_subview_hits_inside(app: &App, inner: Rect, ctx: &str) {
        let mut ids = Vec::new();
        for i in 0..5 {
            ids.push(hit(Click::SettingChoice(i)));
            ids.push(hit(Click::SettingSlot(i)));
            ids.push(hit(Click::AddressRow(i)));
            ids.push(hit(Click::AddressMakeMain(i)));
            ids.push(hit(Click::AddressPublishAlt(i)));
            ids.push(hit(Click::AddressUnpublish(i)));
            ids.push(hit(Click::AddressDeleteLocal(i)));
        }
        for row_idx in 0..PermAction::ALL.len() {
            for &(level, _) in &PermAction::LEVELS {
                ids.push(hit(Click::PermSet(row_idx, level)));
            }
        }
        for target in [
            InputTarget::RoomSettingEncrypt,
            InputTarget::RoomSettingAvatar,
            InputTarget::RoomSettingAlias,
        ] {
            ids.push(HitId::Input(target));
            ids.push(HitId::InputLabel(target));
        }
        for id in ids {
            if let Some(r) = app.hits.rect_of(id) {
                assert!(
                    r.x >= inner.x
                        && r.right() <= inner.right()
                        && r.y >= inner.y
                        && r.bottom() <= inner.bottom(),
                    "{ctx}: hit {id:?} rect {r:?} lies outside inner {inner:?}"
                );
            }
        }
    }

    fn full_settings_details() -> RoomDetails {
        use crate::matrix::{KnownRules, RoomPermissions, RoomSettingsPower};
        RoomDetails {
            name: "rust".into(),
            joined: 3,
            encrypted: Some(false),
            join_rule: Some(RoomJoinRule::Invite),
            known_rules: Some(KnownRules {
                knock: true,
                restricted: true,
                knock_restricted: true,
            }),
            history_visibility: Some(RoomHistory::Shared),
            canonical_alias: Some("#main:example.org".into()),
            alt_aliases: vec!["#alt1:example.org".into(), "#alt2:example.org".into()],
            local_aliases: vec!["#local:example.org".into()],
            own_homeserver: Some("example.org".into()),
            version: Some("10".into()),
            settings_power: RoomSettingsPower {
                can_join_rule: true,
                can_history: true,
                can_guests: true,
                can_encrypt: true,
                can_avatar: true,
                can_aliases: true,
                can_permissions: true,
                can_upgrade: true,
            },
            permissions: RoomPermissions::default(),
            own_power_level: 100,
            ..RoomDetails::default()
        }
    }

    /// Tab went to `[Back]` of the room's picture on a phone, where there was no room for it.
    #[test]
    fn a_button_tab_reaches_in_a_room_setting_is_drawn_at_every_width_of_a_phone() {
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::lineedit::LineEdit;
        use crate::matrix::PermissionsEdit;
        use crate::platform::Platform;

        let focused = |app: &App| -> Option<usize> {
            let Some(Modal::RoomInfo(info)) = &app.modal else {
                panic!("room info is not open");
            };
            match info.on_top.page().expect("a setting is open") {
                SettingSubview::EncryptConfirm { focus, .. }
                | SettingSubview::JoinSpaces { focus, .. }
                | SettingSubview::ListConfirm { focus, .. }
                | SettingSubview::UpgradeConfirm { focus, .. }
                | SettingSubview::Picture { focus, .. }
                | SettingSubview::Addresses { focus, .. } => (*focus > 0).then_some(*focus),
                SettingSubview::Permissions { selected, .. } => {
                    selected.checked_sub(PermAction::ALL.len())
                }
                SettingSubview::JoinRule { .. }
                | SettingSubview::GuestAccess { .. }
                | SettingSubview::History { .. } => None,
            }
        };
        let settings = || {
            let picture = || SettingSubview::Picture {
                path: LineEdit::default(),
                focus: 0,
                error: None,
                notice: None,
                picked: None,
            };
            [
                (
                    "encryption",
                    2,
                    SettingSubview::EncryptConfirm {
                        confirm: LineEdit::default(),
                        focus: 0,
                        error: None,
                    },
                ),
                (
                    "spaces",
                    2,
                    SettingSubview::JoinSpaces {
                        rule: RoomJoinRule::Restricted,
                        rows: Vec::new(),
                        selected: 0,
                        focus: 0,
                        error: None,
                    },
                ),
                (
                    "listed",
                    2,
                    SettingSubview::ListConfirm {
                        focus: 1,
                        scroll: 0,
                    },
                ),
                (
                    "upgrade",
                    2,
                    SettingSubview::UpgradeConfirm {
                        focus: 1,
                        error: None,
                        scroll: 0,
                    },
                ),
                ("no picture", 2, picture()),
                ("picture", 3, picture()),
                (
                    "addresses",
                    3,
                    SettingSubview::Addresses {
                        input: LineEdit::default(),
                        focus: 0,
                        selected: 0,
                        error: None,
                        notice: None,
                    },
                ),
                (
                    "permissions",
                    2,
                    SettingSubview::Permissions {
                        draft: PermissionsEdit::default(),
                        selected: 0,
                        error: None,
                    },
                ),
            ]
        };
        let mut wrong = Vec::new();
        for (width, height) in [(36, 7), (36, 23), (41, 7), (41, 23), (60, 20), (80, 24)] {
            for (name, buttons, subview) in settings() {
                let mut details = full_settings_details();
                details.avatar_url =
                    (name == "picture").then(|| "mxc://example.org/pic".to_owned());
                let (mut app, ..) =
                    render_setting_subview(details, subview, Platform::Terminal, width, height);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut reached = std::collections::BTreeSet::new();
                for _ in 0..5 {
                    app.on_event(InputEvent::Key(KeyEvent::new(
                        KeyCode::Tab,
                        KeyModifiers::NONE,
                    )));
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                    let Some(slot) = focused(&app) else {
                        continue;
                    };
                    reached.insert(slot);
                    if app.hits.rect_of(hit(Click::SettingSlot(slot))).is_none() {
                        wrong.push(format!("{name}, button {slot}, {width}x{height}"));
                    }
                }
                assert_eq!(reached.len(), buttons, "{name}: {reached:?}");
            }
        }
        assert!(wrong.is_empty(), "not drawn: {wrong:#?}");
    }

    /// The preview of a room counted its rows, and placed its buttons, for a popup two
    /// columns wider than the one it is drawn in where the window is no wider than that.
    #[test]
    fn a_room_preview_shows_all_it_says_in_a_narrow_window() {
        use crate::matrix::{PreviewJoinRule, RoomPreview};
        let mut wrong = Vec::new();
        for screen in 30..=80u16 {
            // The popup is at most 66 columns wide, with four of them for its border.
            let inner = usize::from(66.min(screen - 2) - 4);
            // On two lines, the second with only this word: one line with two columns more.
            let text = |last: &str| format!("{} {last}", "y".repeat(inner + 1 - last.len()));
            let found = || RoomPreview {
                room_id: "!club:example.org".into(),
                canonical_alias: None,
                name: Some("Tea Club".into()),
                topic: None,
                avatar: None,
                joined_members: 4,
                join_rule: PreviewJoinRule::Public,
                encrypted: Some(true),
                world_readable: false,
                membership: PreviewMembership::None,
                via: Vec::new(),
                space: false,
            };
            let topic = RoomPreview {
                topic: Some(text("tea")),
                ..found()
            };
            for (name, preview, error, wanted) in [
                ("the topic", Some(topic), None, vec!["tea", "History"]),
                (
                    "the message",
                    Some(found()),
                    Some(text("full")),
                    vec!["full", "History"],
                ),
                (
                    "the message without a preview",
                    None,
                    Some(text("full")),
                    vec!["full"],
                ),
            ] {
                let mut app = App::demo();
                let mut popup = NewPopup::new(Stage::Preview);
                popup.preview = preview;
                popup.error = error;
                let labels: Vec<_> = popup
                    .preview_buttons()
                    .into_iter()
                    .map(|button| button.label())
                    .collect();
                app.modal = Some(Modal::New(Box::new(popup)));
                let mut terminal = Terminal::new(TestBackend::new(screen, 40)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let overlay = app.hits.last_rect_of(HitId::Overlay).unwrap();
                let buffer = terminal.backend().buffer();
                let shown = |area: Rect| -> Vec<String> {
                    (area.y..area.bottom())
                        .map(|y| {
                            (area.x..area.right())
                                .map(|x| buffer[(x, y)].symbol())
                                .collect()
                        })
                        .collect()
                };
                let lines = shown(overlay);
                for word in wanted {
                    if !lines.iter().any(|line| line.contains(word)) {
                        wrong.push(format!("{name}, {screen} columns: no {word:?}"));
                    }
                }
                for (index, label) in labels.into_iter().enumerate() {
                    let drawn = app
                        .hits
                        .rect_of(hit(Click::PreviewBtn(index)))
                        .map(|rect| shown(rect).concat());
                    if drawn.as_deref() != Some(label) {
                        wrong.push(format!("{name}, {screen} columns: {label:?} is {drawn:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn every_room_setting_subview_stays_usable_in_short_windows() {
        use crate::lineedit::LineEdit;
        use crate::matrix::{KnownRules, PermissionsEdit};
        use crate::platform::Platform;

        let sample_spaces = vec![
            SpaceChoice {
                id: "!s0:example.org".into(),
                name: Some("Alpha Space".into()),
                on: true,
                was: true,
            },
            SpaceChoice {
                id: "!s1:example.org".into(),
                name: Some("Beta Space".into()),
                on: false,
                was: false,
            },
            SpaceChoice {
                id: "!s2:example.org".into(),
                name: Some("Gamma Space".into()),
                on: false,
                was: false,
            },
            SpaceChoice {
                id: "!s3:example.org".into(),
                name: Some("Delta Space".into()),
                on: true,
                was: true,
            },
            SpaceChoice {
                id: "!s4:example.org".into(),
                name: Some("Omega Space".into()),
                on: false,
                was: false,
            },
        ];

        let widths = [36u16, 41, 60, 80, 100];
        let heights = 6u16..=24;

        for w in widths {
            for h in heights.clone() {
                let ctx = format!("{w}x{h}");
                let base = full_settings_details();

                // 1. JoinRule (first & last)
                for (sel, needle) in [(0, "▸ Invite only"), (4, "▸ Space members")] {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::JoinRule { selected: sel },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(text.contains(needle), "JoinRule({sel}) {ctx}:\n{text}");
                    assert!(
                        app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                        "JoinRule({sel}) missing hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("JoinRule({sel}) {ctx}"));
                }

                // 2. GuestAccess (first & last)
                for (sel, needle) in [(0, "▸ Forbidden"), (1, "▸ Can join")] {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::GuestAccess { selected: sel },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(text.contains(needle), "GuestAccess({sel}) {ctx}:\n{text}");
                    assert!(
                        app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                        "GuestAccess({sel}) missing hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("GuestAccess({sel}) {ctx}"));
                }

                // 3. History (first & last)
                for (sel, needle) in [(0, "▸ Shared"), (3, "▸ World readable")] {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::History { selected: sel },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(text.contains(needle), "History({sel}) {ctx}:\n{text}");
                    assert!(
                        app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                        "History({sel}) missing hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("History({sel}) {ctx}"));
                }

                // 4. JoinSpaces (populated first/last + empty)
                for (sel, needle) in [(0, "Alpha Space"), (4, "Omega Space")] {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::JoinSpaces {
                            rule: RoomJoinRule::Restricted,
                            rows: sample_spaces.clone(),
                            selected: sel,
                            focus: 0,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(text.contains(needle), "JoinSpaces({sel}) {ctx}:\n{text}");
                    assert!(
                        text.contains("[Save]"),
                        "JoinSpaces({sel}) [Save] {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                        "JoinSpaces({sel}) choice hit {ctx}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "JoinSpaces({sel}) Save hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("JoinSpaces({sel}) {ctx}"));
                }
                {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::JoinSpaces {
                            rule: RoomJoinRule::KnockRestricted,
                            rows: Vec::new(),
                            selected: 0,
                            focus: 0,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains("You are not in any space"),
                        "JoinSpaces(empty) {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "JoinSpaces(empty) Save hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("JoinSpaces(empty) {ctx}"));
                }

                // 5. ListConfirm
                {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::ListConfirm {
                            focus: 1,
                            scroll: 0,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        !lines[0].trim().is_empty(),
                        "ListConfirm top {ctx}:\n{text}"
                    );
                    assert!(text.contains("[List room]"), "ListConfirm {ctx}:\n{text}");
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "ListConfirm hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("ListConfirm {ctx}"));
                }

                // 6. UpgradeConfirm (top & bottom scroll)
                for scroll in [0usize, usize::MAX] {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::UpgradeConfirm {
                            focus: 1,
                            error: None,
                            scroll,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        !lines[0].trim().is_empty(),
                        "UpgradeConfirm({scroll}) top {ctx}:\n{text}"
                    );
                    assert!(
                        text.contains("[Upgrade room]"),
                        "UpgradeConfirm({scroll}) {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "UpgradeConfirm({scroll}) hit {ctx}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("UpgradeConfirm({scroll}) {ctx}"),
                    );
                }

                // 7. EncryptConfirm
                {
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::EncryptConfirm {
                            confirm: LineEdit::default(),
                            focus: 0,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains("Type ENCRYPT"),
                        "EncryptConfirm field {ctx}:\n{text}"
                    );
                    assert!(
                        text.contains("[Turn encryption on]"),
                        "EncryptConfirm button {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits
                            .rect_of(HitId::Input(InputTarget::RoomSettingEncrypt))
                            .is_some(),
                        "EncryptConfirm input hit {ctx}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "EncryptConfirm slot hit {ctx}"
                    );
                    let btn_rect = app
                        .hits
                        .rect_of(hit(Click::SettingSlot(1)))
                        .expect("encrypt button");
                    assert!(
                        btn_rect.y < inner.bottom() - 1,
                        "EncryptConfirm button collided with status at {ctx} (inner={inner:?}, btn={btn_rect:?}):\n{text}"
                    );
                    if inner.height == 3 {
                        let expected = if inner.width >= 39 {
                            "Turning on encryption cannot be undone."
                        } else {
                            "This cannot be undone."
                        };
                        assert!(
                            lines.last().unwrap().contains(expected),
                            "EncryptConfirm h=3 lost warning {ctx}:\n{text}"
                        );
                    }
                    if inner.height == 6 {
                        assert!(
                            lines[4].contains("[Turn encryption on]")
                                && lines[5].contains("Type ENCRYPT in capitals"),
                            "EncryptConfirm inner.height=6 mismatch {ctx}:\n{text}"
                        );
                    }
                    assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm {ctx}"));
                }

                // 8. Picture (native & browser)
                for (platform, has_pic, label) in [
                    (Platform::Terminal, false, "Image path"),
                    (Platform::Browser, true, "Picture"),
                ] {
                    let mut details = base.clone();
                    details.avatar_url = has_pic.then(|| "mxc://example.org/pic".to_owned());
                    let (app, inner, lines) = render_setting_subview(
                        details,
                        SettingSubview::Picture {
                            path: LineEdit::default(),
                            focus: 0,
                            error: None,
                            notice: None,
                            picked: None,
                        },
                        platform,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains(label),
                        "Picture({platform:?}) label {ctx}:\n{text}"
                    );
                    assert!(
                        text.contains("[Set picture]"),
                        "Picture({platform:?}) button {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits
                            .rect_of(HitId::Input(InputTarget::RoomSettingAvatar))
                            .is_some(),
                        "Picture({platform:?}) input hit {ctx}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                        "Picture({platform:?}) slot hit {ctx}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Picture({platform:?}) {ctx}"),
                    );
                }

                // 9. Addresses (editable, empty, confirm_delete, error+confirm_delete, read-only)
                for (sel, focus) in [(0, 0), (3, 0), (3, 1)] {
                    let expected = ["#main", "#alt1", "#alt2", "#local"][sel];
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::Addresses {
                            input: LineEdit::default(),
                            focus,
                            selected: sel,
                            error: None,
                            notice: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    let row_r = app
                        .hits
                        .rect_of(hit(Click::AddressRow(sel)))
                        .unwrap_or_else(|| panic!("Addresses({sel},{focus}) row hit {ctx}"));
                    let row_line = &lines[(row_r.y - inner.y) as usize];
                    assert!(
                        row_line.contains(expected),
                        "Addresses({sel},{focus}) row {ctx} missing {expected}:\n{text}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Addresses({sel},{focus}) {ctx}"),
                    );
                    if sel == 3 && (w == 36 || w == 41) {
                        let has_two_rows =
                            inner.height == 5 || inner.height == 6 || inner.height >= 8;
                        for click in [
                            Click::AddressMakeMain(3),
                            Click::AddressPublishAlt(3),
                            Click::AddressDeleteLocal(3),
                        ] {
                            let pill_r = app.hits.rect_of(hit(click));
                            if has_two_rows {
                                let pr = pill_r.unwrap_or_else(|| {
                                    panic!("Addresses(3,{focus}) missing {click:?} at {ctx} (inner={inner:?}):\n{text}")
                                });
                                assert!(
                                    pr.y == row_r.y + 1 && pr.y < inner.bottom() - 1,
                                    "Addresses(3,{focus}) {click:?} wrong row at {ctx} (row={row_r:?}, pill={pr:?}, inner={inner:?}):\n{text}"
                                );
                            } else {
                                assert!(
                                    pill_r.is_none(),
                                    "Addresses(3,{focus}) unexpected inline {click:?} when avail==1 at {ctx} (inner={inner:?}):\n{text}"
                                );
                            }
                        }
                    }
                    if inner.height >= 4 || focus == 0 {
                        assert!(
                            app.hits
                                .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                                .is_some(),
                            "Addresses({sel},{focus}) input hit {ctx}"
                        );
                    }
                    if inner.height >= 4 || focus > 0 {
                        assert!(
                            app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                            "Addresses({sel},{focus}) button hit {ctx}"
                        );
                    }
                }
                {
                    let mut empty = base.clone();
                    empty.canonical_alias = None;
                    empty.alt_aliases.clear();
                    empty.local_aliases.clear();
                    let (app, inner, lines) = render_setting_subview(
                        empty,
                        SettingSubview::Addresses {
                            input: LineEdit::default(),
                            focus: 0,
                            selected: 0,
                            error: None,
                            notice: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(text.contains("Address"), "Addresses(empty) {ctx}:\n{text}");
                    assert!(
                        text.contains("[Create local]"),
                        "Addresses(empty) button {ctx}:\n{text}"
                    );
                    assert!(
                        app.hits
                            .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                            .is_some(),
                        "Addresses(empty) input hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("Addresses(empty) {ctx}"));
                }
                for with_local_err in [false, true] {
                    let mut details = base.clone();
                    if with_local_err {
                        details.local_aliases_error = Some("Alias fetch failed".into());
                    }
                    let (app, inner, lines) = render_setting_subview_with_info_error(
                        details,
                        SettingSubview::Addresses {
                            input: LineEdit::default(),
                            focus: 0,
                            selected: 3,
                            error: None,
                            notice: None,
                        },
                        Platform::Terminal,
                        (None, Some("#local:example.org")),
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains("click again to confirm."),
                        "Addresses(confirm,err={with_local_err}) {ctx}:\n{text}"
                    );
                    if inner.height >= 7 {
                        assert!(
                            text.contains("Delete local"),
                            "Addresses(confirm,err={with_local_err}) heading {ctx}:\n{text}"
                        );
                    }
                    let row_r = app
                        .hits
                        .rect_of(hit(Click::AddressRow(3)))
                        .unwrap_or_else(|| {
                            panic!("Addresses(confirm,err={with_local_err}) hit {ctx}")
                        });
                    let row_line = &lines[(row_r.y - inner.y) as usize];
                    assert!(
                        row_line.contains("#local"),
                        "Addresses(confirm,err={with_local_err}) row {ctx}:\n{text}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Addresses(confirm,err={with_local_err}) {ctx}"),
                    );
                    if with_local_err && inner.height >= 7 {
                        assert!(
                            text.contains("Alias fetch failed"),
                            "Addresses(confirm+err) lost local error {ctx}:\n{text}"
                        );
                    }
                }
                // An error, of the room before or in this window since, does not hide the
                // question in short windows.
                for error in [None, Some("Could not publish it")] {
                    let (app, inner, lines) = render_setting_subview_with_info_error(
                        base.clone(),
                        SettingSubview::Addresses {
                            input: LineEdit::default(),
                            focus: 0,
                            selected: 3,
                            error: error.map(str::to_owned),
                            notice: None,
                        },
                        Platform::Terminal,
                        (Some("Old room error"), Some("#local:example.org")),
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains("click again to confirm."),
                        "Addresses(confirm+old info.error) {ctx}:\n{text}"
                    );
                    if inner.height >= 7 {
                        assert!(
                            text.contains("Delete local"),
                            "Addresses(confirm+old info.error) heading {ctx}:\n{text}"
                        );
                    }
                    let row_r = app
                        .hits
                        .rect_of(hit(Click::AddressRow(3)))
                        .unwrap_or_else(|| {
                            panic!("Addresses(confirm+old info.error) row hit {ctx}")
                        });
                    assert!(
                        lines[(row_r.y - inner.y) as usize].contains("#local"),
                        "Addresses(confirm+old info.error) row {ctx}:\n{text}"
                    );
                    assert_subview_hits_inside(
                        &app,
                        inner,
                        &format!("Addresses(confirm+old info.error) {ctx}"),
                    );
                }
                {
                    let mut ro = base.clone();
                    ro.settings_power.can_aliases = false;
                    ro.local_aliases_error = Some("Alias fetch failed".into());
                    let (app, inner, lines) = render_setting_subview(
                        ro,
                        SettingSubview::Addresses {
                            input: LineEdit::default(),
                            focus: 0,
                            selected: 3,
                            error: None,
                            notice: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains("Main address:"),
                        "Addresses(ro) {ctx}:\n{text}"
                    );
                    assert!(text.contains("#local"), "Addresses(ro) row {ctx}:\n{text}");
                    assert!(
                        app.hits.rect_of(hit(Click::AddressRow(3))).is_some(),
                        "Addresses(ro) hit {ctx}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("Addresses(ro) {ctx}"));
                    if inner.height >= 4 {
                        assert!(
                            text.contains("Alias fetch failed"),
                            "Addresses(ro) lost local error {ctx}:\n{text}"
                        );
                    }
                }

                // 10. Permissions (editable: first, last action, Save button; read-only)
                for sel in [0usize, 5, 6] {
                    let action_idx = sel.min(PermAction::ALL.len() - 1);
                    let (app, inner, lines) = render_setting_subview(
                        base.clone(),
                        SettingSubview::Permissions {
                            draft: PermissionsEdit::default(),
                            selected: sel,
                            error: None,
                        },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    assert!(
                        text.contains(PermAction::ALL[action_idx].label()),
                        "Permissions({sel}) label {ctx}:\n{text}"
                    );
                    assert!(
                        text.contains("[Save]"),
                        "Permissions({sel}) Save {ctx}:\n{text}"
                    );
                    if inner.width >= 32 {
                        assert!(
                            app.hits
                                .rect_of(hit(Click::PermSet(action_idx, 0)))
                                .is_some(),
                            "Permissions({sel}) perm hit {ctx}"
                        );
                    }
                    let save_rect = app
                        .hits
                        .rect_of(hit(Click::SettingSlot(0)))
                        .expect("Permissions Save hit");
                    assert!(
                        save_rect.y < inner.bottom() - 1,
                        "Permissions({sel}) Save collided with status at {ctx} (inner={inner:?}, save={save_rect:?}):\n{text}"
                    );
                    assert_subview_hits_inside(&app, inner, &format!("Permissions({sel}) {ctx}"));
                }
                {
                    let mut ro = base;
                    ro.settings_power.can_permissions = false;
                    ro.known_rules = Some(KnownRules {
                        knock: true,
                        restricted: true,
                        knock_restricted: true,
                    });
                    for sel in [0usize, 5] {
                        let (app, inner, lines) = render_setting_subview(
                            ro.clone(),
                            SettingSubview::Permissions {
                                draft: PermissionsEdit::default(),
                                selected: sel,
                                error: None,
                            },
                            Platform::Terminal,
                            w,
                            h,
                        );
                        let text = lines.join("\n");
                        assert!(
                            text.contains(PermAction::ALL[sel].label()),
                            "Permissions(ro,{sel}) {ctx}:\n{text}"
                        );
                        assert!(
                            app.hits.rect_of(hit(Click::SettingSlot(1))).is_some(),
                            "Permissions(ro,{sel}) Back hit {ctx}"
                        );
                        assert_subview_hits_inside(
                            &app,
                            inner,
                            &format!("Permissions(ro,{sel}) {ctx}"),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn setting_picker_keeps_selected_choice_visible_across_heights_and_widths() {
        use crate::matrix::KnownRules;
        use crate::platform::Platform;

        let mut details = full_settings_details();
        details.known_rules = Some(KnownRules {
            knock: false,
            restricted: false,
            knock_restricted: false,
        });

        for w in [36u16, 41, 60, 80, 100] {
            for h in 6u16..=24 {
                for (sel, rule) in RoomJoinRule::EDITABLE.iter().enumerate() {
                    let (app, _, lines) = render_setting_subview(
                        details.clone(),
                        SettingSubview::JoinRule { selected: sel },
                        Platform::Terminal,
                        w,
                        h,
                    );
                    let text = lines.join("\n");
                    let start = format!("▸ {}", rule.label().split(' ').next().unwrap());
                    assert!(
                        lines.iter().any(|l| l.starts_with(&start)),
                        "JoinRule wrapped selected choice {sel} ({rule:?}) lost its label line at {w}x{h}:\n{text}"
                    );
                    assert!(
                        app.hits.rect_of(hit(Click::SettingChoice(sel))).is_some(),
                        "JoinRule wrapped selected choice {sel} missing hit at {w}x{h}"
                    );
                }
            }
        }
    }

    /// R8 #1: tapping [Delete] / [Delete local] twice at the exact same screen coordinates
    /// must confirm and delete the local alias, and the confirmation question must be whole
    /// (not truncated) at upright phone widths (36 and 41 columns) as well as desktop.
    #[test]
    fn address_delete_button_stays_under_finger_and_question_is_whole() {
        use crate::config::Config;
        use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use crate::lineedit::LineEdit;
        use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle};
        use crate::platform::Platform;

        let click_at = |column: u16, row: u16| {
            InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let rejoin = |lines: &[String]| -> String {
            lines
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };

        let long_alias = "#very-long-local-room-address-name-for-phone-testing-12345:example.org";
        assert_eq!(long_alias.len(), 70);

        for (w, h, many_aliases, local_alias) in [
            (36u16, 23u16, false, "#local:example.org"),
            (41, 23, false, "#local:example.org"),
            (41, 23, true, "#local:example.org"),
            (36, 23, false, long_alias),
            (41, 23, false, long_alias),
            (60, 23, false, "#local:example.org"),
            (80, 24, false, "#local:example.org"),
            (80, 24, false, long_alias),
        ] {
            let (handle, mut rx) = MatrixHandle::for_test();
            let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
            app.set_platform(Platform::Browser);
            app.set_key_bar(w < 60);
            app.rooms.push(crate::model::Room::new(
                "!room:example.org",
                "rust",
                crate::model::RoomKind::Room,
            ));
            app.active = 0;

            let mut details = full_settings_details();
            details.local_aliases = vec![local_alias.to_owned()];
            if many_aliases {
                details.alt_aliases = (1..=16)
                    .map(|i| format!("#alt{i:02}:example.org"))
                    .collect();
            }
            let target_idx = 1 + details.alt_aliases.len();

            let mut info =
                InfoPopup::new("!room:example.org", "rust", crate::model::RoomKind::Room);
            info.details = Some(details);
            info.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::default(),
                focus: 0,
                selected: target_idx,
                error: None,
                notice: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));

            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let draw_inner =
                |app: &mut App, terminal: &mut Terminal<TestBackend>| -> (Rect, Vec<String>) {
                    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
                    let buf = terminal.backend().buffer();
                    let top = (0..h)
                        .find(|&y| {
                            let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                            row_str.contains(" Room addresses ")
                        })
                        .unwrap_or_else(|| panic!("missing Room addresses popup at {w}x{h}"));
                    let left = (0..w)
                        .take_while(|&x| {
                            let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                            !prefix.contains(" Room addresses ")
                        })
                        .filter(|&x| buf[(x, top)].symbol() == "╭")
                        .last()
                        .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
                    let right = (left + 1..w)
                        .find(|&x| buf[(x, top)].symbol() == "╮")
                        .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
                    let bottom = (top + 1..h)
                        .find(|&y| buf[(left, y)].symbol() == "╰")
                        .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
                    let inner = Rect::new(
                        left + 2,
                        top + 1,
                        (right - left + 1).saturating_sub(4),
                        (bottom - top + 1).saturating_sub(2),
                    );
                    let lines = (inner.y..inner.bottom())
                        .map(|y| {
                            (inner.x..inner.right())
                                .map(|x| buf[(x, y)].symbol())
                                .collect::<String>()
                        })
                        .collect();
                    (inner, lines)
                };

            let (inner1, lines1) = draw_inner(&mut app, &mut terminal);
            let del1 = app
                .hits
                .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
                .unwrap_or_else(|| {
                    panic!(
                        "missing Delete hit before tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                        lines1.join("\n")
                    )
                });
            assert!(
                del1.x >= inner1.x
                    && del1.right() <= inner1.right()
                    && del1.y >= inner1.y
                    && del1.bottom() <= inner1.bottom(),
                "Delete hit outside inner at {w}x{h} (many={many_aliases}): del1={del1:?} inner1={inner1:?}"
            );
            assert_subview_hits_inside(&app, inner1, &format!("tap1 {w}x{h} many={many_aliases}"));

            // First tap arms confirmation without sending a delete command.
            app.on_event(click_at(del1.x, del1.y));
            let mut cmds = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                cmds.push(cmd);
            }
            assert!(
                cmds.is_empty(),
                "first tap should only ask at {w}x{h} (many={many_aliases})"
            );

            let (inner2, lines2) = draw_inner(&mut app, &mut terminal);
            let del2 = app
                .hits
                .rect_of(hit(Click::AddressDeleteLocal(target_idx)))
                .unwrap_or_else(|| {
                    panic!(
                        "missing Delete hit after tap 1 at {w}x{h} (many={many_aliases}):\n{}",
                        lines2.join("\n")
                    )
                });
            assert_eq!(
                del2,
                del1,
                "Delete button moved under the finger at {w}x{h} (many={many_aliases}):\nbefore:\n{}\nafter:\n{}",
                lines1.join("\n"),
                lines2.join("\n")
            );
            // L1: the Address field and all three action buttons stay visible and clickable
            // while the confirmation is up (even with a 70-character address).
            assert!(
                app.hits
                    .rect_of(HitId::Input(InputTarget::RoomSettingAlias))
                    .is_some(),
                "Address input hidden while confirming at {w}x{h} ({local_alias}):\n{}",
                lines2.join("\n")
            );
            for slot in [1usize, 2, 3] {
                assert!(
                    app.hits.rect_of(hit(Click::SettingSlot(slot))).is_some(),
                    "SettingSlot({slot}) hidden while confirming at {w}x{h} ({local_alias}):\n{}",
                    lines2.join("\n")
                );
            }
            assert_subview_hits_inside(&app, inner2, &format!("tap2 {w}x{h} many={many_aliases}"));

            // L2: the action prompt stays whole even with a 70-char address at 36 and 41 columns.
            let whole = rejoin(&lines2);
            let expected_short = short_confirm(w < 60);
            assert!(
                whole.contains("Delete local ") && whole.contains(expected_short),
                "confirmation question truncated at {w}x{h} ({local_alias}):\n{}",
                lines2.join("\n")
            );
            if w >= 80 && local_alias == "#local:example.org" {
                assert!(
                    whole.contains(
                        "Delete local #local:example.org? Press Del or click again to confirm."
                    ),
                    "wide confirmation question changed at {w}x{h}:\n{}",
                    lines2.join("\n")
                );
            }

            // Second tap at the exact same coordinates must delete the alias.
            app.clicks_apart();
            app.on_event(click_at(del1.x, del1.y));
            while let Ok(cmd) = rx.try_recv() {
                cmds.push(cmd);
            }
            assert!(
                cmds.iter().any(|cmd| matches!(
                    cmd,
                    MatrixCmd::Manage(ManageCmd::DeleteLocalAlias { room_id, alias })
                        if room_id == "!room:example.org" && alias == local_alias
                )),
                "second tap at same coords did not delete at {w}x{h} (many={many_aliases}): cmds={cmds:?}"
            );
        }

        // (The last address of the list is the long one.)
        let with_long_alias = || crate::matrix::RoomDetails {
            local_aliases: vec![long_alias.to_owned()],
            ..full_settings_details()
        };

        // L2 short sideways phone (41x9, 41x10, with/without key bar): the short confirmation
        // stays whole on the status row without shifting the list.
        for (w, h, key_bar) in [
            (41u16, 9u16, true),
            (41, 9, false),
            (41, 10, true),
            (41, 10, false),
            (36, 9, true),
        ] {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(with_long_alias());
            info.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::default(),
                focus: 0,
                selected: 3,
                error: None,
                notice: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Address(long_alias.to_owned())));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let screen_text: String = (0..h)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            let expected_short = short_confirm(key_bar);
            assert!(
                screen_text.contains(expected_short),
                "short confirmation truncated at {w}x{h} key_bar={key_bar}:\n{screen_text}"
            );
        }

        // Narrow widths (< 36 cols): short confirmation wraps cleanly across two lines
        // without truncating or moving the delete pill between presses.
        for (w, h, key_bar, check_btn) in [
            (35u16, 20u16, false, true),
            (34, 20, false, true),
            (32, 20, false, true),
            (24, 20, false, false),
            (24, 20, true, false),
        ] {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(with_long_alias());
            info.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::default(),
                focus: 0,
                selected: 3,
                error: None,
                notice: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let before = check_btn.then(|| {
                app.hits
                    .rect_of(hit(Click::AddressDeleteLocal(3)))
                    .expect("delete button")
            });
            app.set_window_asks(Some(About::Address(long_alias.to_owned())));
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            if let Some(before) = before {
                assert_eq!(
                    app.hits.rect_of(hit(Click::AddressDeleteLocal(3))),
                    Some(before),
                    "delete button shifted at {w}x{h}"
                );
            }
            let buf = terminal.backend().buffer();
            let words = (0..h)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join(" ")
                .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let expected_short = short_confirm(key_bar);
            assert!(
                words.contains(expected_short),
                "short_confirm({key_bar}) cut at {w}x{h}: {words}"
            );
        }

        // When a narrow short window (24x16 + key_bar -> 4 inner rows, room=18 < 21) cannot fit
        // the wrapped confirmation without covering the field, buttons, or selected row, the
        // pending confirmation is withdrawn rather than shown truncated.
        {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(with_long_alias());
            info.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::default(),
                focus: 0,
                selected: 3,
                error: None,
                notice: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Address(long_alias.to_owned())));
            let mut terminal = Terminal::new(TestBackend::new(24, 16)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            assert_eq!(
                app.window_asks(),
                None,
                "unreadable confirmation should be cleared at 24x16+key_bar"
            );
        }
    }

    /// R8 #2 + L3: both irreversible encryption warning sentences must wrap and stay whole at
    /// upright phone widths (36 and 41 columns), and at short sideways heights (e.g. 41x8)
    /// "cannot be undone." stays whole without being cut off mid-word.
    #[test]
    fn encrypt_warning_is_whole_at_phone_width() {
        use crate::lineedit::LineEdit;
        use crate::platform::Platform;

        let draw_encrypt = |w: u16, h: u16, key_bar: bool| -> (App, Rect, Vec<String>) {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(full_settings_details());
            info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                confirm: LineEdit::default(),
                focus: 0,
                error: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buf = terminal.backend().buffer();
            let top = (0..h)
                .find(|&y| {
                    let row_str: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                    row_str.contains(" Turn encryption ON ")
                })
                .unwrap_or_else(|| panic!("missing Turn encryption ON popup at {w}x{h}"));
            let left = (0..w)
                .take_while(|&x| {
                    let prefix: String = (0..=x).map(|c| buf[(c, top)].symbol()).collect();
                    !prefix.contains(" Turn encryption ON ")
                })
                .filter(|&x| buf[(x, top)].symbol() == "╭")
                .last()
                .unwrap_or_else(|| panic!("missing popup left border at {w}x{h}"));
            let right = (left + 1..w)
                .find(|&x| buf[(x, top)].symbol() == "╮")
                .unwrap_or_else(|| panic!("missing popup right border at {w}x{h}"));
            let bottom = (top + 1..h)
                .find(|&y| buf[(left, y)].symbol() == "╰")
                .unwrap_or_else(|| panic!("missing popup bottom border at {w}x{h}"));
            let inner = Rect::new(
                left + 2,
                top + 1,
                (right - left + 1).saturating_sub(4),
                (bottom - top + 1).saturating_sub(2),
            );
            let lines: Vec<String> = (inner.y..inner.bottom())
                .map(|y| {
                    (inner.x..inner.right())
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect();
            (app, inner, lines)
        };

        for (w, h) in [(36u16, 23u16), (41, 23), (60, 23), (80, 24)] {
            let (app, inner, lines) = draw_encrypt(w, h, w < 60);
            let joined = lines
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            for sentence in [
                "Turning on encryption cannot be undone.",
                "You will not be able to turn encryption off later.",
            ] {
                assert!(
                    joined.contains(sentence),
                    "EncryptConfirm lost {sentence:?} at {w}x{h}:\n{}",
                    lines.join("\n")
                );
            }
            assert!(
                joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
                "EncryptConfirm missing field/buttons at {w}x{h}:\n{}",
                lines.join("\n")
            );
            assert_subview_hits_inside(&app, inner, &format!("EncryptConfirm whole {w}x{h}"));
        }

        // L3: short sideways heights (3..=5 inner rows) keep "cannot be undone." whole.
        for (w, h, key_bar) in [
            (41u16, 8u16, true),
            (41, 9, true),
            (41, 8, false),
            (41, 7, false),
            (36, 8, true),
            (36, 9, true),
            (36, 7, false),
        ] {
            let (app, inner, lines) = draw_encrypt(w, h, key_bar);
            let joined = lines
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                joined.contains("cannot be undone."),
                "EncryptConfirm cut warning at {w}x{h} key_bar={key_bar} (inner={inner:?}):\n{}",
                lines.join("\n")
            );
            assert!(
                joined.contains("Type ENCRYPT") && joined.contains("[Turn encryption on]"),
                "EncryptConfirm missing field/buttons at {w}x{h} key_bar={key_bar}:\n{}",
                lines.join("\n")
            );
            assert_subview_hits_inside(
                &app,
                inner,
                &format!("EncryptConfirm short {w}x{h} kb={key_bar}"),
            );
        }
    }

    #[test]
    fn addresses_and_permissions_subviews_show_loading_without_details() {
        for subview in [
            SettingSubview::Addresses {
                input: crate::lineedit::LineEdit::new(),
                focus: 0,
                selected: 0,
                error: None,
                notice: None,
            },
            SettingSubview::Permissions {
                draft: crate::matrix::PermissionsEdit::default(),
                selected: 0,
                error: None,
            },
        ] {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            info.on_top = OnTop::Page(subview);
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            assert!(format!("{}", terminal.backend()).contains("Loading…"));
        }
    }

    #[test]
    fn invite_footer_mentions_tab_with_results_and_specific_enter_verb() {
        let mut form = NewPopup::new(Stage::Invite);
        form.single = true;
        form.past = Some(crate::matrix::PastMessages::Shareable);
        form.user_results.push(crate::matrix::UserMatch {
            user_id: "@bob:example.org".to_owned(),
            display_name: Some("Bob".to_owned()),
            avatar: None,
        });
        assert_eq!(footer(&form), "↑↓ pick · Tab sharing · Enter · Esc close");

        form.past = Some(crate::matrix::PastMessages::NoCrossSigning);
        assert_eq!(footer(&form), "↑↓ pick · Enter · Esc close");

        form.user_results.clear();
        assert_eq!(footer(&form), "Enter invite · Esc close");

        form.user.set("@bob:example.org");
        form.join_request = Some("@bob:example.org".to_owned());
        assert_eq!(footer(&form), "Enter accept · Esc close");
    }

    #[test]
    fn room_info_at_80x24_leaves_two_row_toast_uncovered() {
        let mut app = App::demo();
        let room = app.rooms[app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(full_settings_details());
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let row0_before = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 before");
        let overlay_before = app.hits.rect_of(HitId::Overlay).expect("overlay before");

        app.show_toast(
            "Warning: a long waiting notice that wraps onto two lines at eighty columns so both \
             rows must stay visible beneath room info.",
        );
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let overlay = app.hits.rect_of(HitId::Overlay).expect("room info overlay");
        let row0_during = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 during");
        assert_eq!(
            overlay.y, overlay_before.y,
            "room info top moved with 2-row toast"
        );
        assert_eq!(
            (row0_during.x, row0_during.y),
            (row0_before.x, row0_before.y),
            "row 0 shifted with 2-row toast"
        );
        assert!(
            overlay.bottom() <= 22,
            "room info covered row 22: {overlay:?}"
        );
        let buf = terminal.backend().buffer();
        let row_text = |y: u16| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
        let row22 = row_text(22);
        let row23 = row_text(23);
        assert!(
            row22.contains("Warning: a long waiting notice"),
            "row 22: {row22:?}"
        );
        assert!(row23.contains("beneath room info."), "row 23: {row23:?}");

        app.toast = None;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let overlay_after = app.hits.rect_of(HitId::Overlay).expect("overlay after");
        let row0_after = app.hits.rect_of(hit(Click::Row(0))).expect("row 0 after");
        assert_eq!(
            overlay_after.y, overlay_before.y,
            "room info top moved after toast cleared"
        );
        assert_eq!(
            (row0_after.x, row0_after.y),
            (row0_before.x, row0_before.y),
            "row 0 shifted after toast cleared"
        );
    }

    #[test]
    fn join_request_reasons_are_bounded_and_unselected_capped_at_41_cols() {
        use crate::config::Config;
        use crate::matrix::{MatrixHandle, RoomKnockRequest};
        use crate::platform::Platform;

        let huge_reason = format!(
            "{}END500 {}BEYOND500 {}",
            "word ".repeat(88),
            "x ".repeat(40),
            "extra ".repeat(11_000)
        );
        assert!(huge_reason.len() > 60 * 1024);

        let (handle, _rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        app.rooms.push(crate::model::Room::new(
            "!room:example.org",
            "Room",
            crate::model::RoomKind::Room,
        ));
        app.active = 0;

        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.knock_requests = (0..200)
            .map(|i| RoomKnockRequest {
                user_id: format!("@k{i:03}:example.org"),
                name: format!("K{i:03}"),
                reason: Some(huge_reason.clone()),
                acceptable: true,
                declinable: true,
                bannable: true,
            })
            .collect();
        let rows = {
            info.details = Some(details);
            info.rows()
        };
        let leave_idx = rows
            .iter()
            .position(|r| matches!(r, InfoRow::Leave))
            .expect("leave row");
        let knock0_idx = rows
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(0)))
            .expect("knock 0 row");
        let knock199_idx = rows
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(199)))
            .expect("knock 199 row");

        info.selected = leave_idx;
        info.reveal = true;
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        let read_rows = |terminal: &Terminal<TestBackend>| {
            let buf = terminal.backend().buffer();
            (0..23)
                .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
        };

        // Bring `Leave` into view, then scroll down past it so unselected K000 and K001 are shown.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        app.on_event(crate::input::InputEvent::Scroll {
            column: 20,
            row: 10,
            lines: 8,
        });
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen_rows = read_rows(&terminal);
        let y0 = screen_rows
            .iter()
            .position(|line| line.contains("K000"))
            .unwrap_or_else(|| panic!("K000 row missing:\n{}", screen_rows.join("\n")));
        let y1 = screen_rows
            .iter()
            .position(|line| line.contains("K001"))
            .unwrap_or_else(|| panic!("K001 row missing:\n{}", screen_rows.join("\n")));
        assert_eq!(
            y1 - y0,
            3,
            "unselected K000 should emit 1 row + 2 reason lines:\n{}",
            screen_rows.join("\n")
        );
        assert!(
            screen_rows[y0 + 2].contains('…'),
            "truncated unselected reason missing ellipsis: {:?}",
            screen_rows[y0 + 2]
        );

        // Selected knock request displays the full bounded 500-col reason, never 60 KB.
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.selected = knock0_idx;
            info.reveal = true;
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let mut selected_text = read_rows(&terminal).join("\n");
        // Scroll through the bounded 500-col reason (~17 wrapped lines + buttons at 41×23)
        // so both its tail and K001 immediately after it are verified.
        for _ in 0..2 {
            app.on_event(crate::input::InputEvent::Scroll {
                column: 20,
                row: 10,
                lines: 8,
            });
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            selected_text.push('\n');
            selected_text.push_str(&read_rows(&terminal).join("\n"));
        }
        assert!(
            selected_text.contains("END500"),
            "selected reason did not show bounded tail:\n{selected_text}"
        );
        assert!(
            selected_text.contains("K001"),
            "K001 did not follow K000's bounded reason:\n{selected_text}"
        );
        assert!(
            !selected_text.contains("BEYOND500"),
            "selected reason exceeded 500-col bound:\n{selected_text}"
        );
        assert!(
            !selected_text.contains("extra"),
            "selected reason leaked text beyond 500-col bound:\n{selected_text}"
        );

        // Selecting the last of 200 requests keeps scroll small (proving all 199 unselected
        // 60 KB requests stayed capped instead of expanding to thousands of lines each).
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.selected = knock199_idx;
            info.reveal = true;
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        match &app.modal {
            Some(Modal::RoomInfo(info)) => {
                assert!(
                    info.scroll <= 200 * 3 + 50,
                    "unbounded unselected knock reasons inflated scroll to {}",
                    info.scroll
                );
            }
            other => panic!("expected room info modal: {other:?}"),
        }
    }

    #[test]
    fn join_request_shows_buttons_full_reason_and_touch_hints_at_41_cols() {
        use crate::config::Config;
        use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle, RoomKnockRequest};
        use crate::platform::Platform;

        let reason = "Please let me join to help review the weekend notes together.";
        let (handle, mut rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        app.rooms.push(crate::model::Room::new(
            "!room:example.org",
            "Room",
            crate::model::RoomKind::Room,
        ));
        app.active = 0;
        let mut info = InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
        let mut details = full_settings_details();
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@carol:example.org".to_owned(),
            name: "Carol".to_owned(),
            reason: Some(reason.to_owned()),
            acceptable: true,
            declinable: true,
            bannable: true,
        }];
        info.details = Some(details);
        info.selected = info
            .rows()
            .iter()
            .position(|r| matches!(r, InfoRow::KnockRequest(0)))
            .expect("knock row");
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let words = (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
            .split([' ', '│'])
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(words.contains(reason), "reason clipped at 41 cols: {words}");
        assert!(!words.contains("Del"), "phone hint mentioned Del: {words}");
        assert!(
            !words.contains("Alt-B"),
            "phone hint mentioned Alt-B: {words}"
        );
        assert!(
            words.contains("Tap accept / decline / ban"),
            "missing touch hint: {words}"
        );
        assert!(app.hits.rect_of(hit(Click::KnockAccept)).is_some());
        let decline = app
            .hits
            .rect_of(hit(Click::KnockDecline))
            .expect("decline button");
        assert!(app.hits.rect_of(hit(Click::KnockBan)).is_some());

        let click = |column: u16, row: u16| {
            InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.on_event(click(decline.x, decline.y));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let confirm_words = (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
            .split([' ', '│'])
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            confirm_words.contains("Tap again to decline, Esc to keep"),
            "missing touch decline prompt: {confirm_words}"
        );
        assert!(
            !confirm_words.contains("Del"),
            "touch decline prompt mentioned Del: {confirm_words}"
        );
        let decline_again = app
            .hits
            .rect_of(hit(Click::KnockDecline))
            .expect("decline button after confirm");
        assert_eq!(decline_again, decline);
        app.clicks_apart();
        app.on_event(click(decline_again.x, decline_again.y));
        let mut declined = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(
                cmd,
                MatrixCmd::Manage(ManageCmd::DeclineKnock { room_id, user_id, .. })
                    if room_id == "!room:example.org" && user_id == "@carol:example.org"
            ) {
                declined = true;
            }
        }
        assert!(declined, "tapping decline twice did not decline knock");
    }

    /// Also the questions that Enter or a click answers on a computer.
    #[test]
    fn every_question_about_a_room_asks_for_a_tap_on_a_phone() {
        use crate::model::RoomKind::{Invite, Knock, Person, Room};
        let bob = || "@bob:example.org".to_owned();
        for (kind, leave) in [
            (Room, "Tap again to leave, Esc to stay"),
            (Person, "Tap again to leave, Esc to stay"),
            (Invite, "Tap again to decline, Esc to keep it"),
            (Knock, "Tap again to withdraw, Esc to keep waiting"),
        ] {
            let info = InfoPopup::new("!room:example.org", "Room", kind);
            let tap = confirm_prompt(&info, &Confirm::Leave, true);
            assert_eq!(confirm_keys(&tap), leave);
            for confirm in [
                Confirm::Leave,
                Confirm::Remove(bob()),
                Confirm::DeclineKnock(bob()),
                Confirm::Unban(bob()),
                Confirm::NewChat(bob()),
                Confirm::RemoveFromSpace("!space:example.org".into()),
                Confirm::RemoveChild("!child:example.org".into()),
            ] {
                let tap = confirm_prompt(&info, &confirm, true);
                assert!(tap.starts_with("Tap again to "), "{tap}");
                let key = confirm_prompt(&info, &confirm, false);
                let (name, rest) = key.split_once(' ').unwrap();
                assert!(matches!(name, "Enter" | "Del" | "Click"), "{key}");
                assert_eq!(tap, format!("Tap {rest}"));
            }
        }
        let mut space = InfoPopup::new("!space:example.org", "Team", Room);
        space.space = true;
        assert_eq!(
            confirm_prompt(&space, &Confirm::Leave, true),
            "Tap again to leave, Esc to stay · the rooms in it are not left"
        );
    }

    #[test]
    fn touch_confirm_questions_never_mention_del_at_41_cols() {
        use crate::keywords::KeywordsPopup;
        use crate::lineedit::LineEdit;
        use crate::matrix::{RoomKnockRequest, RoomMember, SpaceChild, SpaceDetails};
        use crate::platform::Platform;

        let check_screen = |label: &str, app: &mut App, expected: &str, allow_delete_word: bool| {
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            let buf = terminal.backend().buffer();
            let raw_lines: Vec<String> = (0..23)
                .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect();
            let joined = raw_lines
                .join(" ")
                .split(|c: char| c.is_whitespace() || matches!(c, '│' | '╭' | '╮' | '╰' | '╯'))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                joined.contains(expected),
                "{label}: missing expected touch prompt {expected:?}:\n{}",
                raw_lines.join("\n")
            );
            let question = crate::ui::question_words(app)
                .unwrap_or_else(|| panic!("{label}: question_words was None"));
            assert!(
                question.starts_with("Tap again"),
                "{label}: question_words={question:?} did not start with 'Tap again'"
            );
            let has_del_token = raw_lines.iter().any(|line| {
                line.split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == "Del")
            });
            assert!(
                !has_del_token,
                "{label}: standalone 'Del' appeared on phone screen:\n{}",
                raw_lines.join("\n")
            );
            if !allow_delete_word {
                assert!(
                    !joined.contains("Del"),
                    "{label}: 'Del' appeared on phone screen:\n{}",
                    raw_lines.join("\n")
                );
            }

            // Desktop counterpart without key bar keeps the Del wording.
            app.set_key_bar(false);
            let desktop = crate::ui::question_words(app)
                .unwrap_or_else(|| panic!("{label}: desktop question_words was None"));
            assert!(
                desktop.starts_with("Del "),
                "{label}: desktop question_words={desktop:?} did not start with 'Del '"
            );
        };

        // 1. Confirm::Remove (member removal)
        {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            let mut details = full_settings_details();
            details.members = vec![RoomMember {
                user_id: "@bob:example.org".into(),
                name: "Bob".into(),
                role: crate::matrix::MemberRole::User,
                power_level: 0,
                invited: false,
                banned: false,
                own: false,
                removable: true,
                bannable: true,
                unbannable: false,
                role_editable: false,
            }];
            info.details = Some(details);
            let rows = info.rows();
            info.selected = rows
                .iter()
                .position(|r| matches!(r, InfoRow::Member(0)))
                .expect("member row");
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Row(Confirm::Remove("@bob:example.org".into()))));
            check_screen(
                "Confirm::Remove",
                &mut app,
                "Tap again to remove, Esc to keep",
                false,
            );
        }

        // 2. Confirm::Unban (banned member)
        {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            let mut details = full_settings_details();
            details.members = vec![RoomMember {
                user_id: "@mallory:example.org".into(),
                name: "Mallory".into(),
                role: crate::matrix::MemberRole::User,
                power_level: 0,
                invited: false,
                banned: true,
                own: false,
                removable: false,
                bannable: false,
                unbannable: true,
                role_editable: false,
            }];
            info.details = Some(details);
            let rows = info.rows();
            info.selected = rows
                .iter()
                .position(|r| matches!(r, InfoRow::Member(0)))
                .expect("banned member row");
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Row(Confirm::Unban(
                "@mallory:example.org".into(),
            ))));
            check_screen(
                "Confirm::Unban",
                &mut app,
                "Tap again to unban, Esc to keep",
                false,
            );
        }

        // 3. Confirm::RemoveChild (space child)
        {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!space:example.org", "Team", crate::model::RoomKind::Room);
            info.space = true;
            let mut details = full_settings_details();
            details.space = Some(SpaceDetails {
                children: vec![SpaceChild {
                    room_id: "!child:example.org".into(),
                    name: "General".into(),
                    joined: true,
                    space: false,
                    suggested: false,
                    via: vec!["example.org".into()],
                }],
                more: false,
                can_edit: true,
            });
            info.details = Some(details);
            let rows = info.rows();
            info.selected = rows
                .iter()
                .position(|r| matches!(r, InfoRow::Child(0)))
                .expect("child row");
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Row(Confirm::RemoveChild(
                "!child:example.org".into(),
            ))));
            check_screen(
                "Confirm::RemoveChild",
                &mut app,
                "Tap again to remove, Esc to keep",
                false,
            );
        }

        // 4. Confirm::DeclineKnock
        {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            let mut details = full_settings_details();
            details.knock_requests = vec![RoomKnockRequest {
                user_id: "@carol:example.org".into(),
                name: "Carol".into(),
                reason: Some("Let me in".into()),
                acceptable: true,
                declinable: true,
                bannable: true,
            }];
            info.details = Some(details);
            let rows = info.rows();
            info.selected = rows
                .iter()
                .position(|r| matches!(r, InfoRow::KnockRequest(0)))
                .expect("knock row");
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Row(Confirm::DeclineKnock(
                "@carol:example.org".into(),
            ))));
            check_screen(
                "Confirm::DeclineKnock",
                &mut app,
                "Tap again to decline, Esc to keep",
                false,
            );
        }

        // 5. RoomInfo Addresses local-alias delete confirmation
        {
            let mut app = App::demo();
            let mut info =
                InfoPopup::new("!room:example.org", "Room", crate::model::RoomKind::Room);
            info.details = Some(full_settings_details());
            info.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::default(),
                focus: 0,
                selected: 3,
                error: None,
                notice: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app.set_window_asks(Some(About::Address("#local:example.org".into())));
            check_screen("About::Address", &mut app, "Tap again to confirm.", true);
        }

        // 6. Keywords removal confirmation
        {
            let mut app = App::demo();
            let mut popup = KeywordsPopup::new(Some((vec!["alpha".into(), "beta".into()], 2)));
            popup.place.selected = 1;
            app.modal = Some(Modal::Keywords(popup));
            app.set_window_asks(Some(About::Keyword("beta".into())));
            check_screen(
                "About::Keyword",
                &mut app,
                "Tap again to remove, Esc to keep",
                false,
            );
        }
    }
}
