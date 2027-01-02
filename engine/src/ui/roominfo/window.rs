//! The window "Room info" as a whole ([`draw_info`]). Its list is made anew for each frame
//! ([`Entry`]): the facts about the room and the rows below them. Then it is decided how far the
//! list is scrolled and what stands in the last rows, as a hint may take several of them and a
//! question must not cover its row. The lines that are in sight are drawn after that, and at last a
//! page of the settings, if one is open.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::bottom_line::{confirm_prompt, status_text};
use super::buttons::{buttons_width, draw_pill_buttons, tight_pills_width};
use super::facts::{fact, format_retention, wrapped_fact};
use super::knocks::{bounded_knock_reason, knock_buttons, knock_id_and_reason};
use super::row::info_row;
use super::space_rooms::child_buttons;
use super::subviews::draw_setting_subview;
use super::{Entry, hit, info_rect};
use crate::app::App;
use crate::app::question::About;
use crate::manage::{Ask, Click, Confirm, InfoPopup, InfoRow};
use crate::rowguard::CHOOSE_ANOTHER;
use crate::scroll::{self, Drawn};
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::modal::{popup, popup_told};
use crate::ui::moderation::{
    BAN_PROMPT_ROWS, RoleQuestion, RoleRows, at_stake, draw_ban_prompt, draw_role_chooser,
    title_naming, title_room,
};
use crate::ui::row_words::{
    MORE, MOST_HINT_ROWS, Words, ask_span, draw_words, more_after, wrap_hint_with_more, wrap_words,
};

/// Lines of topic shown before it is cut.
const TOPIC_LINES: usize = 6;

/// `text` in lines of its own, `room` columns wide.
fn text_lines(theme: &Theme, role: Role, text: &str, room: usize) -> impl Iterator<Item = Entry> {
    let style = theme.style(role);
    let lines = wrap(text, room).into_iter();
    lines.map(move |line| Entry::Text(Line::from(Span::styled(line, style))))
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
    } else if highlighted.is_none() && !info.opening() {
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
            // (No Del key there: the button `remove` stands with the room.)
            "Enter open · Esc close"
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
    // What became of it has the last rows. In the lowest window it stands in the title, so that no
    // row moves below a finger. Only a title that names somebody stays, for they are at stake, and
    // while something is asked nothing older is told.
    let told = status_text(info, None, current, None, app.key_bar);
    let told = Some(told).filter(|(_, role)| info.busy.is_some() || *role != Role::Muted);
    let told = told.filter(|_| app.question().is_none());
    let has_room = rect.height >= 6;
    let stake = at_stake(app, info.on_top.reason());
    let has_status = has_room || (told.is_some() && stake.is_some());
    let inner = match (stake, told) {
        (Some(user_id), _) => {
            let title = title_naming(title, info.name_of(&user_id), &user_id, title_room(rect));
            popup(frame, app, area, rect, &title, footer)
        }
        (None, Some((text, role))) if !has_room => {
            popup_told(frame, app, area, rect, (&text, role), footer)
        }
        (None, _) => popup(frame, app, area, rect, title, footer),
    };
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
            if info.not_loaded.is_none() {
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
            if let Some(text) = info.accepting_shares() {
                entries.extend(text_lines(&theme, Role::Muted, text, room));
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
            let space = info.details.as_ref().and_then(|d| d.space.as_ref());
            if let Some(why) = space.and_then(|space| space.names_error.as_deref()) {
                let text = format!("Some names could not be loaded: {}", sanitize_line(why));
                entries.extend(text_lines(&theme, Role::Muted, &text, room));
            }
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
                entries.push(Entry::RowButtons(index));
            }
        }
        if let Some(child) = info.child(*row)
            && Some(index) == highlighted
            && info.busy.is_none()
        {
            let buttons = child_buttons(child, app.child_joined(child), info.can_edit_children());
            if buttons_width(&buttons) + 12 > room.saturating_sub(2) {
                entries.push(Entry::RowButtons(index));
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
        if !info.looks_for().is_empty() {
            entries.push(Entry::Text(Line::from(Span::styled(
                "  no member matches",
                theme.style(Role::Muted),
            ))));
        }
    } else if !heading_done
        && let Some(error) = info.details.as_ref().and_then(|d| d.members_error.as_ref())
    {
        // Beside a list the selected member says it.
        entries.push(Entry::Text(Line::default()));
        entries.push(Entry::Text(Line::from(Span::styled(
            "Members",
            theme.style(Role::SidebarSection),
        ))));
        entries.extend(text_lines(&theme, Role::Error, &sanitize_line(error), room));
    }

    // Bottom rows are kept for the selected row's hint (wrapped when narrow) and "↓ more";
    // inline moderation prompts sit just above them. They have what the keys act on, so
    // in a low window the list gives way to them, down to one row.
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
        Entry::Text(_) | Entry::KnockReason(_) | Entry::RowButtons(_) => false,
    });
    let selected_end = selected_line.map_or(0, |start| {
        let mut end = start;
        if !typing_blind {
            while matches!(
                entries.get(end + 1),
                Some(Entry::KnockReason(_) | Entry::RowButtons(_))
            ) {
                end += 1;
            }
        }
        end
    });
    // (A question needs the room itself.)
    let below = &entries[(selected_end + 1).min(entries.len())..];
    let more_rows =
        app.question().is_some() || below.iter().any(|entry| matches!(entry, Entry::Row(..)));
    let shown_to = scroll::with_the_rest(selected_end, more_rows, entries.len());
    // The row that asks stays where it was. A question is only open while it can be read:
    // where it cannot, the second press must not count.
    let ways = match app.question() {
        Some(About::Row(Confirm::Leave)) if seen => {
            let lost = [app.question_loses(), app.question_loses_in_short()];
            info.ways_to_ask_to_leave(lost, app.key_bar)
        }
        Some(About::Row(question)) if seen => {
            let prompt = confirm_prompt(info, question, app.key_bar);
            vec![Ask::of(sanitize_line(&prompt))]
        }
        _ => Vec::new(),
    };
    let last_way = ways.len().saturating_sub(1);
    let asked = ways.into_iter().enumerate().find_map(|(n, way)| {
        // Where nothing shorter is left to say it covers more of the list, if it has to.
        let most = match n == last_way {
            true => MOST_HINT_ROWS.max(wrap_words(&way.whole, room).len() + 1),
            false => MOST_HINT_ROWS,
        };
        let line = selected_line.unwrap_or(info.scroll);
        let span = selected_line.map_or(1, |start| (selected_end - start + 1) as u16);
        let stay = Drawn::stay(info.drawn, inner, Some(line));
        let list = (line, info.scroll, entries.len());
        let placed = ask_span(&way, most, room, inner.height, stay, list, span)?;
        Some((placed, way.words))
    });
    let (asked, prompt) = asked.unzip();
    let asks = asked.is_some();
    if asks {
        app.question_is_shown();
    }
    let blank = asked.as_ref().map_or(0, |(stay, _)| stay.blank);
    let joined = info.selected_child().map(|child| app.child_joined(child));
    let (hint_text, hint_role) = status_text(info, prompt.as_deref(), current, joined, app.key_bar);
    let hint_text = app.or_unreached(hint_text);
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
                } else if shown_to >= scroll + cur_page {
                    scroll = (shown_to + 1).saturating_sub(cur_page).min(line);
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
        if let Entry::Row(index, _) | Entry::RowButtons(index) = entry
            && seen
        {
            info.guard.row_at(rect, *index);
        }
        match entry {
            Entry::Text(line) | Entry::KnockReason(line) => {
                crate::ui::draw_line(frame.buffer_mut(), rect, line);
            }
            Entry::RowButtons(index) => {
                let Some(row) = rows.get(*index).copied() else {
                    continue;
                };
                let (full, short) = if let Some(req) = info.knock_request(row) {
                    (knock_buttons(req, false), knock_buttons(req, true))
                } else if let Some(child) = info.child(row) {
                    let joined = app.child_joined(child);
                    let buttons = child_buttons(child, joined, info.can_edit_children());
                    (buttons.clone(), buttons)
                } else {
                    continue;
                };
                // Under the name, or from the edge where that takes the room they need.
                let under = Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(2), 1);
                let (buttons, pill_rect) = if tight_pills_width(&full) <= under.width.into() {
                    (full, under)
                } else if tight_pills_width(&full) <= rect.width.into() {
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

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::matrix::RoomKnockRequest;
    use crate::modal::Modal;
    use crate::ui::roominfo::tests::full_settings_details;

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
}
