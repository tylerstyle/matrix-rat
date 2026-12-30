//! The window with the settings: a list that scrolls, each with its value, and at the bottom what
//! the selected one does. How the values look stands in [`values`].

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{centered, popup, row};
use crate::app::App;
use crate::app::question::About;
use crate::modal::{Setting, SettingKind, SettingsMenu};
use crate::notify::NotificationPermission;
use crate::scroll::{self, Drawn};
use crate::text::{truncate, width};
use crate::theme::Role;

mod values;
use values::{
    SETTING_LABEL, SettingVisual, SettingWidths, allow_button_fit, connection_spans,
    connection_visual_parts, cycle_spans, notify_spans, push_setting_visuals, state_role,
    toggle_dot_role,
};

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

pub(super) fn settings(frame: &mut Frame, app: &mut App, area: Rect, menu: &mut SettingsMenu) {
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
