use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::hit::{Button, HitId};
use crate::action::{Action, Pane};
use crate::app::{App, ComposeMode};
use crate::text::truncate;
use crate::theme::{Role, Theme};

const MAX_TEXT_ROWS: usize = 6;

/// Glyph drawn centred in the phone Send block beside the message box (`U+27A4`, native
/// 1-cell advance in the bundled DejaVu Sans Mono regular and bold fonts).
pub const SEND_GLYPH: &str = "➤";
/// Width of the phone Send block at `>= 36` columns (`6×3` cells = `54.1 × 54.0 px` square).
pub const SEND_BLOCK_WIDE: u16 = 6;
/// Width of the phone Send block below `36` columns (never smaller).
pub const SEND_BLOCK_NARROW: u16 = 5;
/// Height of the phone Send block (matches a 1-row message box incl. borders; stays 3 rows
/// tall and bottom-aligned when a multi-line draft grows the box).
pub const SEND_BLOCK_HEIGHT: u16 = 3;
const SEND_BLOCK_GAP: u16 = 1;
const SEND_BLOCK_WIDE_MIN_COLS: u16 = 36;
const COMPOSER_MIN_BOX_COLS: u16 = 6;

/// Splits `area` into `(message_box, Some(send_block))` on the phone layout (`key_bar`),
/// or `(area, None)` on terminal / desktop layouts (or degenerate widths).
pub fn split_send_block(area: Rect, show_send_block: bool) -> (Rect, Option<Rect>) {
    if !show_send_block || area.height < SEND_BLOCK_HEIGHT {
        return (area, None);
    }
    let block_w = if area.width >= SEND_BLOCK_WIDE_MIN_COLS {
        SEND_BLOCK_WIDE
    } else {
        SEND_BLOCK_NARROW
    };
    let reserve = block_w + SEND_BLOCK_GAP;
    if area.width < reserve + COMPOSER_MIN_BOX_COLS {
        return (area, None);
    }
    let box_w = area.width - reserve;
    let box_rect = Rect::new(area.x, area.y, box_w, area.height);
    let send_rect = Rect::new(
        area.x + box_w + SEND_BLOCK_GAP,
        area.bottom() - SEND_BLOCK_HEIGHT,
        block_w,
        SEND_BLOCK_HEIGHT,
    );
    (box_rect, Some(send_rect))
}

/// Width available to the composer box itself inside an `area_width`-column chat pane.
pub fn box_width(area_width: u16, show_send_block: bool) -> u16 {
    split_send_block(
        Rect::new(0, 0, area_width, SEND_BLOCK_HEIGHT),
        show_send_block,
    )
    .0
    .width
}

/// Picks a clearly muted-yet-legible foreground colour for the disabled Send block (`➤`)
/// on `bg`, guaranteeing WCAG contrast `>= 3.0` against `bg` in every RGB and 256-colour
/// theme while keeping it visually softer ("off") than the enabled `Role::Pill` accent.
pub(super) fn disabled_send_fg(theme: &Theme, bg: Color) -> Option<Color> {
    let bg_rgb = crate::theme::color_to_rgb(bg)?;
    let meets = |c: Color| {
        c != bg
            && crate::theme::color_to_rgb(c)
                .is_some_and(|fg_rgb| crate::theme::contrast_ratio(fg_rgb, bg_rgb) >= 3.0)
    };
    if let Some(muted) = theme.style(Role::Muted).fg.filter(|&c| c != Color::Reset)
        && meets(muted)
    {
        return Some(muted);
    }
    let start = theme
        .style(Role::Muted)
        .fg
        .and_then(crate::theme::color_to_rgb)
        .unwrap_or(bg_rgb);
    // Aim toward Role::Text.fg when it has >= 3:1 contrast against `bg`, otherwise toward
    // white or black (whichever has stronger contrast against `bg`).
    let text_rgb = theme
        .style(Role::Text)
        .fg
        .and_then(crate::theme::color_to_rgb)
        .filter(|&rgb| crate::theme::contrast_ratio(rgb, bg_rgb) >= 3.0);
    let target = text_rgb.unwrap_or_else(|| {
        if crate::theme::contrast_ratio([255, 255, 255], bg_rgb)
            >= crate::theme::contrast_ratio([0, 0, 0], bg_rgb)
        {
            [255, 255, 255]
        } else {
            [0, 0, 0]
        }
    });
    // Step from `muted` toward `target` until the rendered colour (including 256-colour
    // quantization via `theme.color`) reaches >= 3.3:1 (comfortably >= 3.0:1, still softer
    // than full text).
    for step in 1u16..=20 {
        let blend = |a: u8, b: u8| -> u8 {
            let num = u16::from(a) * (20 - step) + u16::from(b) * step;
            ((num + 10) / 20) as u8
        };
        let r = blend(start[0], target[0]);
        let g = blend(start[1], target[1]);
        let b = blend(start[2], target[2]);
        let candidate = theme.color(r, g, b);
        if let Some(fg_rgb) = crate::theme::color_to_rgb(candidate)
            && candidate != bg
            && crate::theme::contrast_ratio(fg_rgb, bg_rgb) >= 3.3
        {
            return Some(candidate);
        }
    }
    let fallback = theme.color(target[0], target[1], target[2]);
    if meets(fallback) {
        return Some(fallback);
    }
    let extreme = if crate::theme::contrast_ratio([255, 255, 255], bg_rgb)
        >= crate::theme::contrast_ratio([0, 0, 0], bg_rgb)
    {
        Color::White
    } else {
        Color::Black
    };
    Some(extreme)
}

/// Filled-rectangle style for the phone Send block: accent fill + on-accent bold glyph when
/// enabled (`Role::Pill`), muted fill + legible (`>= 3:1`) glyph when disabled (never
/// `fg == bg`, including `terminal`, 256-colour, and `NO_COLOR`).
pub(super) fn send_block_style(theme: &Theme, enabled: bool) -> Style {
    if enabled {
        theme.style(Role::Pill)
    } else if let Some(bg) = theme
        .style(Role::MessageSelected)
        .bg
        .filter(|&c| c != Color::Reset)
    {
        if let Some(fg) = disabled_send_fg(theme, bg) {
            Style::new().fg(fg).bg(bg)
        } else {
            let fg = theme
                .style(Role::Text)
                .fg
                .filter(|&c| c != bg)
                .unwrap_or(Color::Reset);
            Style::new().fg(fg).bg(bg).add_modifier(Modifier::DIM)
        }
    } else if theme
        .style(Role::MessageSelected)
        .add_modifier
        .contains(Modifier::REVERSED)
    {
        Style::new().add_modifier(Modifier::REVERSED | Modifier::DIM)
    } else {
        theme.style(Role::Muted).add_modifier(Modifier::DIM)
    }
}

fn draw_send_block(frame: &mut Frame, app: &mut App, rect: Rect) {
    let style = send_block_style(&app.theme, app.composer_submit_enabled());
    let w = usize::from(rect.width);
    let blank = " ".repeat(w);
    let mid_row = rect.y + rect.height / 2;
    let left_pad = w.saturating_sub(1) / 2;
    let right_pad = w.saturating_sub(1 + left_pad);
    let center = format!(
        "{}{SEND_GLYPH}{}",
        " ".repeat(left_pad),
        " ".repeat(right_pad)
    );
    for y in rect.y..rect.bottom() {
        let text = if y == mid_row {
            center.as_str()
        } else {
            blank.as_str()
        };
        frame.render_widget(
            Line::from(Span::styled(text, style)),
            Rect::new(rect.x, y, rect.width, 1),
        );
    }
    app.hits.add(rect, HitId::ComposerSend);
}

/// The symbols of the buttons at the right end of the composer's first row. They are
/// named in this one place, so that a setting can offer another set later.
pub struct ComposerSymbols {
    /// Records a voice message.
    pub mic: &'static str,
    /// In the microphone's place while a recording runs: a click stops it.
    pub stop: &'static str,
    /// Attaches a file.
    pub clip: &'static str,
    /// Opens the emoji picker.
    pub smiley: &'static str,
    /// The cells each symbol is given, whatever it is drawn with.
    pub cell: u16,
}

pub const SYMBOLS: ComposerSymbols = ComposerSymbols {
    mic: "🎤",
    stop: "■",
    clip: "📎",
    smiley: "🙂",
    cell: 2,
};

/// What the microphone button shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mic {
    /// Recording is not offered here: there is no button.
    Hidden,
    Idle,
    /// A recording runs: the button stops it.
    Recording,
}

/// The buttons from left to right: microphone (where recording is offered),
/// paperclip, smiley.
fn buttons(mic: Mic) -> Vec<(&'static str, Action)> {
    let mut buttons = Vec::with_capacity(3);
    match mic {
        Mic::Hidden => {}
        Mic::Idle => buttons.push((SYMBOLS.mic, Action::RecordVoice)),
        Mic::Recording => buttons.push((SYMBOLS.stop, Action::RecordVoice)),
    }
    buttons.push((SYMBOLS.clip, Action::Attach));
    buttons.push((SYMBOLS.smiley, Action::OpenEmoji));
    buttons
}

/// Columns kept free at the right for the buttons: one of space before each.
fn reserve(mic: Mic) -> u16 {
    buttons(mic).len() as u16 * (1 + SYMBOLS.cell)
}

fn text_width(pane_width: u16, mic: Mic) -> usize {
    // Borders, one column of padding on each side, and the buttons.
    pane_width.saturating_sub(4 + reserve(mic)).max(1) as usize
}

/// Height of the composer pane for the current text.
pub fn height(app: &App, pane_width: u16) -> u16 {
    let rows = app
        .composer
        .layout(text_width(pane_width, app.mic_button()))
        .len();
    let banner = u16::from(app.compose_mode != ComposeMode::Normal);
    let files = super::attach::rows(app.attachments().len());
    let recording = u16::from(app.recording_here().is_some());
    rows.clamp(1, MAX_TEXT_ROWS) as u16 + 2 + banner + recording + files
}

/// The row a recording shows above the text: that it runs, how long, how loud, and
/// what ends it. What does not fit is left out from the right.
fn recording_line(app: &App, view: crate::app::RecordingView, width: usize) -> String {
    use crate::app::TakePhase;
    let clock = crate::audio::clock(view.elapsed);
    let parts: Vec<String> = match view.phase {
        TakePhase::Starting => vec!["● starting…".to_owned(), "Esc discards".to_owned()],
        TakePhase::Saving => vec![format!("● {clock} saving…")],
        TakePhase::Running => {
            let ends = if view.held {
                "let go to stop".to_owned()
            } else if app.key_bar_visible() {
                "■ stops".to_owned()
            } else {
                match app.record_key() {
                    Some(key) => format!("{key} stops"),
                    None => "click ■ to stop".to_owned(),
                }
            };
            let mut parts = vec![format!("● {clock} {}", crate::audio::bars(&[view.level]))];
            if let Some(left) = view.remaining {
                parts.push(format!("{left}s left"));
            }
            parts.push(ends);
            parts.push("Esc discards".to_owned());
            parts
        }
    };
    let mut line = String::new();
    for (index, part) in parts.iter().enumerate() {
        let next = if index == 0 {
            part.clone()
        } else {
            format!("{line} · {part}")
        };
        if index > 0 && crate::text::width(&next) > width {
            break;
        }
        line = next;
    }
    truncate(&line, width)
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let keybar = super::show_keybar(app, frame.area());
    let (area, send_rect) = split_send_block(area, keybar);
    if let Some(send_rect) = send_rect {
        draw_send_block(frame, app, send_rect);
    }
    let in_thread = app.thread_open();
    let title = if in_thread { "Thread reply" } else { "Message" };
    let mut block = super::pane_block(app, Pane::Composer, title);
    let mut leads = None;
    if let Some(said) = app.sends_wait_here() {
        // Between the corners, with a space on each side.
        let width = usize::from(area.width.saturating_sub(4));
        let line = if crate::text::width(&said.wide) <= width {
            said.wide
        } else {
            truncate(&said.narrow, width)
        };
        let line = format!(" {line} ");
        let role = match said.leads_to {
            Some(_) => Role::Error,
            None => Role::Muted,
        };
        leads = said.leads_to.map(|action| {
            let width = crate::text::width(&line) as u16;
            let bottom = area.bottom().saturating_sub(1);
            (Rect::new(area.x + 1, bottom, width, 1), action)
        });
        block = block.title_bottom(Line::from(Span::styled(line, app.theme.style(role))));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Pane(Pane::Composer));
    if let Some((words, action)) = leads {
        app.hits.add(words.intersection(area), HitId::Do(action));
    }
    draw_own_badge(frame, app, area, title);
    // Until a row shows them, waiting files count as not seen.
    app.attach.hidden = !app.attachments().is_empty();
    if inner.width < 3 || inner.height == 0 {
        return;
    }
    let theme = &app.theme;
    let mut text_area = Rect::new(inner.x + 1, inner.y, inner.width - 2, inner.height);

    // Reply / edit banner.
    let banner = match app.compose_mode {
        ComposeMode::Normal => None,
        ComposeMode::Reply(i) => app.room().and_then(|r| r.messages.get(i)).map(|m| {
            let body = m.body.replace('\n', " ");
            format!("↩ Replying to {}: {body}", m.sender_name())
        }),
        // With the key that gives it up: not in every preset is that Esc.
        ComposeMode::Edit(_) => Some(format!(
            "✎ Editing your message · {} cancel",
            app.keymap.cancel_compose_label()
        )),
    };
    if let Some(banner) = banner {
        let rect = Rect::new(text_area.x, text_area.y, text_area.width, 1);
        let close = " ✕ ";
        let label = truncate(&banner, (rect.width as usize).saturating_sub(4));
        frame.render_widget(
            Line::from(Span::styled(label, theme.style(Role::Banner))),
            rect,
        );
        if rect.width > 4 {
            let close_rect = Rect::new(rect.right() - 3, rect.y, 3, 1);
            frame.render_widget(
                Line::from(Span::styled(close, theme.style(Role::Muted))),
                close_rect,
            );
            app.hits
                .add(close_rect, HitId::Button(Button::CancelCompose));
        }
        text_area.y += 1;
        text_area.height = text_area.height.saturating_sub(1);
    }
    // A recording that runs, where there is a row to spare (the status line shows it
    // in any case).
    if let Some(view) = app.recording_here()
        && text_area.height > 1
    {
        let rect = Rect::new(text_area.x, text_area.y, text_area.width, 1);
        let line = recording_line(app, view, rect.width as usize);
        frame.render_widget(
            Line::from(Span::styled(line, theme.style(Role::Error))),
            rect,
        );
        text_area.y += 1;
        text_area.height -= 1;
    }
    // Files waiting to be sent, one line each; the text keeps at least one row.
    let scope = app.attach_scope();
    let files = app.attach.files(scope.as_ref());
    let file_rows = super::attach::rows(files.len()).min(text_area.height.saturating_sub(1));
    if file_rows > 0 {
        let rect = Rect::new(text_area.x, text_area.y, text_area.width, file_rows);
        super::attach::draw(
            frame,
            files,
            scope.as_ref(),
            &app.attach,
            &app.audio,
            app.platform,
            app.browser_voice_enabled(),
            theme,
            &mut app.hits,
            rect,
        );
        text_area.y += file_rows;
        text_area.height -= file_rows;
    }
    let has_files = !files.is_empty();
    // Without a row for them, Enter does not send them.
    app.attach.hidden = has_files && file_rows == 0;
    if text_area.height == 0 {
        return;
    }

    // The buttons at the right end of the first text row. Too narrow for them and
    // some text: none is drawn (the keys and the palette still do the same).
    let mic = app.mic_button();
    let reserve = reserve(mic);
    if text_area.width > reserve + 4 {
        text_area.width -= reserve;
        let mut x = text_area.right() + 1;
        for (symbol, action) in buttons(mic) {
            let button = Rect::new(x, text_area.y, SYMBOLS.cell, 1);
            let role = if symbol == SYMBOLS.stop {
                Role::Error
            } else {
                Role::Muted
            };
            frame.render_widget(Line::from(Span::styled(symbol, theme.style(role))), button);
            app.hits.add(button, HitId::Do(action));
            x += SYMBOLS.cell + 1;
        }
    }

    let max = text_area.width as usize;
    let lines = app.composer.layout(max);
    let (cursor_row, cursor_col) = app.composer.cursor_position(&lines);
    let visible = text_area.height as usize;
    // Scroll the text so the cursor row stays visible.
    let first = if cursor_row >= visible {
        cursor_row + 1 - visible
    } else {
        0
    };
    let focused = app.focus == Pane::Composer;
    // The cursor and the selection only with nothing over the message box. Else the
    // cursor shows through it, or stays lit under it.
    let typing_here = app.typing_in_composer();
    let selection = typing_here.then(|| app.composer.selection()).flatten();
    let cursor_pos = (typing_here && selection.is_none()).then(|| {
        let x = text_area.x + (cursor_col as u16).min(text_area.width.saturating_sub(1));
        let y = text_area.y + (cursor_row - first) as u16;
        (x, y)
    });
    app.composer_view = crate::app::ComposerView {
        area: text_area,
        width: max,
        first_row: first,
        cursor: cursor_pos,
    };

    if app.composer.is_empty() {
        let hint = if has_files && focused {
            if keybar {
                "Add a caption".to_owned()
            } else {
                match app.keymap.label_in(
                    crate::keymap::Context::Composer,
                    crate::action::Action::Send,
                ) {
                    Some(k) => format!("Add a caption, or press {k} to send"),
                    None => "Add a caption".to_owned(),
                }
            }
        } else if focused && in_thread {
            "Reply in thread…".to_owned()
        } else if focused {
            "Type a message…".to_owned()
        } else if keybar {
            "Tap to write".to_owned()
        } else {
            match app
                .keymap
                .label_for(crate::action::Action::Focus(crate::action::Pane::Composer))
            {
                Some(k) => format!("Click here or press {k} to write"),
                None => "Click here to write".to_owned(),
            }
        };
        let hint = truncate(&hint, text_area.width as usize);
        frame.render_widget(
            Line::from(Span::styled(hint, theme.style(Role::Placeholder))),
            text_area,
        );
    } else {
        // Dimmed whenever typing would not land here.
        let style = if !focused {
            theme.style(Role::Muted)
        } else {
            ratatui::style::Style::new()
        };
        let sel_style = theme.style(Role::Pill).remove_modifier(Modifier::BOLD);
        let full = app.composer.text();
        for (n, line) in lines.iter().skip(first).take(visible).enumerate() {
            let rect = Rect::new(text_area.x, text_area.y + n as u16, text_area.width, 1);
            let ls = line.range.start;
            let le = line.range.end;
            let rendered = selection
                .and_then(|(ss, se)| {
                    let hs = ss.max(ls);
                    let he = se.min(le);
                    let crosses_break = line.hard_end && ss <= le && se > le;
                    if hs >= he && !crosses_break {
                        return None;
                    }
                    let mut spans = Vec::new();
                    if ls < hs {
                        spans.push(Span::styled(full[ls..hs].to_owned(), style));
                    }
                    if hs < he {
                        spans.push(Span::styled(full[hs..he].to_owned(), sel_style));
                    }
                    if he < le {
                        spans.push(Span::styled(full[he..le].to_owned(), style));
                    }
                    if crosses_break
                        && crate::text::width(&full[ls..le]) < usize::from(text_area.width)
                    {
                        spans.push(Span::styled(" ", sel_style));
                    }
                    Some(Line::from(spans))
                })
                .unwrap_or_else(|| Line::from(Span::styled(full[ls..le].to_owned(), style)));
            crate::ui::draw_line(frame.buffer_mut(), rect, &rendered);
        }
    }
    app.hits.add(text_area, HitId::ComposerText);

    if let Some((x, y)) = cursor_pos {
        frame.set_cursor_position(Position::new(x, y));
    }
}

/// Compact own-profile pill on the composer's top border when signed in.
fn draw_own_badge(frame: &mut Frame, app: &mut App, area: Rect, title: &str) {
    if area.height == 0 || (app.own_profile.is_none() && app.user_id.is_none()) {
        return;
    }
    let name = app
        .own_profile
        .as_ref()
        .and_then(|p| p.display_or_localpart(app.room_id().as_deref(), app.user_id.as_deref()))
        .or_else(|| {
            app.user_id
                .as_deref()
                .map(crate::matrix::fallback_localpart)
        })
        .unwrap_or_else(|| "you".to_owned());
    let clean_name = crate::text::sanitize_line(&name);
    let display = if clean_name.is_empty() {
        "you".to_owned()
    } else {
        clean_name
    };
    let left_reserved = 6 + crate::text::width(title) as u16;
    let avail = area.width.saturating_sub(left_reserved + 2) as usize;
    if avail < 6 {
        return;
    }
    let max_name = avail.saturating_sub(5).min(24);
    let short_name = truncate(&display, max_name);
    let pill_w = (1 + 2 + 1 + crate::text::width(&short_name) + 1) as u16;
    if pill_w >= area.width.saturating_sub(left_reserved) {
        return;
    }
    let pill_x = area.right().saturating_sub(pill_w + 2);
    let pill_rect = Rect::new(pill_x, area.y, pill_w, 1);
    let theme = app.theme.clone();
    let color_key = app.user_id.as_deref().unwrap_or(&display);
    let tile = super::image::avatar_tile(&theme, color_key, &display);
    let line = Line::from(vec![
        Span::raw(" "),
        tile,
        Span::raw(" "),
        Span::styled(short_name, theme.style(Role::Title)),
        Span::raw(" "),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), pill_rect, &line);
    app.hits.add(pill_rect, HitId::Button(Button::OwnProfile));
    if let Some(url) = app.own_profile.as_ref().and_then(|p| p.avatar.as_deref()) {
        let cells = Rect::new(pill_x + 1, area.y, 2, 1);
        let covered = super::image::background_covered(app);
        let avatar = super::image::Avatar::user(cells);
        super::image::draw_avatar(frame, &mut app.images, &theme, url, avatar, covered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_kept_for_the_buttons_follows_which_are_shown() {
        // Two buttons of two cells with a space before each, as it always was.
        assert_eq!(reserve(Mic::Hidden), 6);
        assert_eq!(reserve(Mic::Idle), 9);
        assert_eq!(reserve(Mic::Recording), 9);
        assert_eq!(text_width(40, Mic::Hidden), 30);
        assert_eq!(text_width(40, Mic::Idle), 27);
        assert_eq!(text_width(3, Mic::Idle), 1);

        let symbols = |mic| -> Vec<&str> { buttons(mic).into_iter().map(|b| b.0).collect() };
        assert_eq!(symbols(Mic::Hidden), [SYMBOLS.clip, SYMBOLS.smiley]);
        assert_eq!(
            symbols(Mic::Idle),
            [SYMBOLS.mic, SYMBOLS.clip, SYMBOLS.smiley]
        );
        assert_eq!(
            symbols(Mic::Recording),
            [SYMBOLS.stop, SYMBOLS.clip, SYMBOLS.smiley]
        );
        // No symbol is wider than the cells it is given.
        for symbol in [SYMBOLS.mic, SYMBOLS.stop, SYMBOLS.clip, SYMBOLS.smiley] {
            assert!(crate::text::width(symbol) <= usize::from(SYMBOLS.cell));
        }
    }

    /// The composer alone, `width` columns wide: which buttons can be clicked.
    fn clickable(app: &mut App, width: u16) -> Vec<Action> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(width, 3)).unwrap();
        app.hits.clear();
        terminal
            .draw(|frame| draw(frame, app, Rect::new(0, 0, width, 3)))
            .unwrap();
        [Action::RecordVoice, Action::Attach, Action::OpenEmoji]
            .into_iter()
            .filter(|action| app.hits.rect_of(HitId::Do(*action)).is_some())
            .collect()
    }

    #[test]
    fn the_buttons_vanish_together_where_they_would_leave_no_room_for_text() {
        // The pane's border and one column of padding each side: 4 columns around
        // the text. The buttons need their room and more than 4 columns of text.
        let edge = |mic: Mic| 4 + reserve(mic) + 4;

        let mut app = App::demo();
        assert_eq!(app.mic_button(), Mic::Hidden);
        assert_eq!(edge(Mic::Hidden), 14);
        assert!(clickable(&mut app, 14).is_empty());
        assert_eq!(clickable(&mut app, 15), [Action::Attach, Action::OpenEmoji]);

        // With the microphone the three need more room, and below it none is drawn:
        // not the two that would still fit.
        let tool = |name: &str| {
            crate::audio::recorder::Tool::new(std::path::PathBuf::from(name), Vec::new())
        };
        app.set_test_recorder(tool("/nonexistent/capture"), tool("/nonexistent/encoder"));
        assert_eq!(edge(Mic::Idle), 17);
        assert!(clickable(&mut app, 15).is_empty());
        assert!(clickable(&mut app, 17).is_empty());
        let all = [Action::RecordVoice, Action::Attach, Action::OpenEmoji];
        assert_eq!(clickable(&mut app, 18), all);
        // The last button ends one column before the border.
        let smiley = app.hits.rect_of(HitId::Do(Action::OpenEmoji)).unwrap();
        assert_eq!(smiley.right(), 18 - 2);
    }

    #[test]
    fn ones_own_picture_is_made_for_its_two_cells_beside_a_larger_one() {
        use crate::images::testing::{decoded, kitty};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use std::collections::HashMap;
        const URL: &str = "mxc://example.org/face";

        // With room previews the room list draws pictures four cells by two; the
        // composer's corner draws one's own two by one. Here they are the same.
        let mut app = App::demo();
        app.images = crate::images::ImageStore::new(kitty());
        app.room_previews = true;
        app.rooms[app.active].messages.clear();
        app.rooms[app.active].avatar = Some(URL.into());
        app.own_profile = Some(crate::matrix::OwnProfile {
            display_name: Some("me".into()),
            avatar: Some(URL.into()),
            room_names: Default::default(),
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| super::super::draw(frame, &mut app))
            .unwrap();
        app.images.on_avatar(URL, Ok(decoded(96, 96)));

        terminal
            .draw(|frame| super::super::draw(frame, &mut app))
            .unwrap();
        let mut cells: HashMap<_, usize> = HashMap::new();
        let mut sent = Vec::new();
        for cell in terminal.backend().buffer().content() {
            let symbol = cell.symbol();
            if symbol.contains('\u{10EEEE}') {
                // The picture a cell shows is told by its colour.
                *cells.entry(cell.fg).or_default() += 1;
            }
            if let Some(at) = symbol.find(",s=") {
                let size = &symbol[at + 1..];
                sent.push(size[..size.find(",m=").unwrap()].to_owned());
            }
        }
        // Two pictures, each with all of its cells: 40 by 40 pixels for four cells by
        // two, 20 by 20 for two cells by one.
        let mut counts: Vec<usize> = cells.into_values().collect();
        counts.sort_unstable();
        assert_eq!(counts, [2, 8]);
        sent.sort();
        assert_eq!(sent, ["s=20,v=20,c=2,r=1", "s=40,v=40,c=4,r=2"]);

        // Both stay: nothing is sent or deleted again.
        terminal
            .draw(|frame| super::super::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!(!buffer.content().iter().any(|c| c.symbol().contains('\x1b')));
        assert!(app.images.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn send_block_and_disabled_paste_keep_contrast_across_every_theme_and_no_color() {
        let check_style = |label: &str, style: Style| {
            if let (Some(fg), Some(bg)) = (style.fg, style.bg)
                && fg != Color::Reset
                && bg != Color::Reset
            {
                assert_ne!(
                    fg, bg,
                    "{label}: foreground and background collapsed to {fg:?}"
                );
            }
        };

        let mut themes: Vec<(String, Theme)> = Vec::new();
        for name in Theme::builtin_names() {
            let base = Theme::builtin(&name).unwrap();
            let mut c256 = base.clone();
            c256.downgrade_to_256();
            let mut no_color = base.clone();
            no_color.strip_colors();
            themes.push((name.clone(), base));
            themes.push((format!("{name} (256)"), c256));
            themes.push((format!("{name} (NO_COLOR)"), no_color));
        }
        // Custom theme where muted == surface_high == darkgray without a message_selected override.
        let custom = Theme::parse(
            "[palette]\nbg = \"black\"\nfg = \"white\"\nsurface = \"black\"\n\
             surface_high = \"darkgray\"\nmuted = \"darkgray\"\nprimary = \"blue\"\n\
             on_primary = \"white\"\n",
            "same-gray",
        )
        .unwrap();
        themes.push(("same-gray".to_owned(), custom));

        for (label, theme) in &themes {
            let enabled = send_block_style(theme, true);
            let disabled = send_block_style(theme, false);
            let paste_off = super::super::keybar::disabled_paste_style(theme);
            check_style(&format!("{label} send enabled"), enabled);
            check_style(&format!("{label} send disabled"), disabled);
            check_style(&format!("{label} paste disabled"), paste_off);
            if let (Some(fg), Some(bg)) = (
                disabled.fg.and_then(crate::theme::color_to_rgb),
                disabled.bg.and_then(crate::theme::color_to_rgb),
            ) {
                let ratio = crate::theme::contrast_ratio(fg, bg);
                assert!(
                    ratio >= 3.0,
                    "{label}: disabled Send block contrast {ratio:.2} < 3.0 (fg={fg:?}, bg={bg:?})"
                );
            }
            assert_ne!(
                enabled, disabled,
                "{label}: enabled and disabled Send block must look distinct"
            );
            assert!(
                paste_off.add_modifier.contains(Modifier::DIM),
                "{label}: disabled Paste must be dimmed"
            );
        }

        // Terminal theme and NO_COLOR keep REVERSED | DIM for disabled Send vs REVERSED | BOLD
        // (or coloured Pill) for enabled Send.
        let term = Theme::builtin("terminal").unwrap();
        let term_dis = send_block_style(&term, false);
        assert!(term_dis.add_modifier.contains(Modifier::REVERSED));
        assert!(term_dis.add_modifier.contains(Modifier::DIM));

        let mut nc = Theme::builtin("rat-dark").unwrap();
        nc.strip_colors();
        let nc_en = send_block_style(&nc, true);
        let nc_dis = send_block_style(&nc, false);
        assert!(
            nc_en
                .add_modifier
                .contains(Modifier::REVERSED | Modifier::BOLD)
        );
        assert!(
            nc_dis
                .add_modifier
                .contains(Modifier::REVERSED | Modifier::DIM)
        );
        assert!(!nc_dis.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn send_block_is_6x3_at_36_plus_and_5x3_below_36() {
        assert_eq!(SEND_BLOCK_WIDE, 6);
        assert_eq!(SEND_BLOCK_NARROW, 5);
        assert_eq!(SEND_BLOCK_HEIGHT, 3);

        let (box41, send41) = split_send_block(Rect::new(0, 10, 41, 3), true);
        assert_eq!(box41, Rect::new(0, 10, 34, 3));
        assert_eq!(send41, Some(Rect::new(35, 10, 6, 3)));
        assert_eq!(box_width(41, true), 34);

        let (box36, send36) = split_send_block(Rect::new(0, 10, 36, 3), true);
        assert_eq!(box36, Rect::new(0, 10, 29, 3));
        assert_eq!(send36, Some(Rect::new(30, 10, 6, 3)));

        let (box35, send35) = split_send_block(Rect::new(0, 10, 35, 3), true);
        assert_eq!(box35, Rect::new(0, 10, 29, 3));
        assert_eq!(send35, Some(Rect::new(30, 10, 5, 3)));
    }

    #[test]
    fn selection_highlights_cells_and_hides_cursor_until_cleared() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::demo();
        app.focus = Pane::Composer;
        app.composer.set_text_with_cursor("hello world here", 16);
        app.set_composer_selection(Some((6, 11)));
        assert_eq!(app.composer.selection(), Some((6, 11)));
        assert_eq!(app.composer.cursor(), 16);

        let sel_style = app.theme.style(Role::Pill).remove_modifier(Modifier::BOLD);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut app, Rect::new(0, 0, 40, 5)))
            .unwrap();
        assert!(app.composer_view.cursor.is_none());
        assert!(!app.composer_view.area.is_empty());

        let buf = terminal.backend().buffer();
        let row = app.composer_view.area.y;
        let x0 = app.composer_view.area.x;
        let cell_at = |offset: u16| &buf[(x0 + offset, row)];
        // "hello " (0..6) is unhighlighted.
        for i in 0..6 {
            assert_ne!(cell_at(i).bg, sel_style.bg.unwrap());
        }
        // "world" (6..11) carries Role::Pill colours without BOLD.
        for (i, expected) in "world".chars().enumerate() {
            let cell = cell_at(6 + i as u16);
            assert_eq!(cell.symbol(), expected.encode_utf8(&mut [0; 4]));
            assert_eq!(Some(cell.fg), sel_style.fg);
            assert_eq!(Some(cell.bg), sel_style.bg);
            assert!(!cell.modifier.contains(Modifier::BOLD));
        }
        // " here" (11..16) is unhighlighted.
        for i in 11..16 {
            assert_ne!(cell_at(i).bg, sel_style.bg.unwrap());
        }

        // Clearing selection restores the cursor and removes the highlight.
        app.set_composer_selection(None);
        terminal
            .draw(|frame| draw(frame, &mut app, Rect::new(0, 0, 40, 5)))
            .unwrap();
        assert!(app.composer_view.cursor.is_some());
        for i in 6..11 {
            assert_ne!(
                terminal.backend().buffer()[(x0 + i, row)].bg,
                sel_style.bg.unwrap()
            );
        }
    }

    #[test]
    fn selection_renders_across_multiline_empty_line_and_wide_emoji() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        // Multi-line selection across an empty line.
        let mut app = App::demo();
        app.focus = Pane::Composer;
        app.composer.set_text("aa\n\nbb");
        app.set_composer_selection(Some((0, 4))); // "aa\n\n"
        let sel_style = app.theme.style(Role::Pill).remove_modifier(Modifier::BOLD);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut app, Rect::new(0, 0, 40, 6)))
            .unwrap();
        let buf = terminal.backend().buffer();
        let area = app.composer_view.area;
        // Row 0: "aa" + trailing newline space all highlighted.
        for col in 0..3 {
            assert_eq!(Some(buf[(area.x + col, area.y)].bg), sel_style.bg);
        }
        // Row 1 (empty line): 1-cell space highlight.
        assert_eq!(Some(buf[(area.x, area.y + 1)].bg), sel_style.bg);
        // Row 2: "bb" unhighlighted.
        assert_ne!(Some(buf[(area.x, area.y + 2)].bg), sel_style.bg);

        // Width-2 emoji selection.
        let text = "hi 👍🏽 bye";
        let emoji_start = 3;
        let emoji_end = emoji_start + "👍🏽".len();
        app.composer.set_text(text);
        app.set_composer_selection(Some((emoji_start, emoji_end)));
        terminal
            .draw(|frame| draw(frame, &mut app, Rect::new(0, 0, 40, 6)))
            .unwrap();
        let buf = terminal.backend().buffer();
        let area = app.composer_view.area;
        assert_ne!(Some(buf[(area.x + 2, area.y)].bg), sel_style.bg);
        assert_eq!(buf[(area.x + 3, area.y)].symbol(), "👍🏽");
        assert_eq!(Some(buf[(area.x + 3, area.y)].fg), sel_style.fg);
        assert_eq!(Some(buf[(area.x + 3, area.y)].bg), sel_style.bg);
        assert!(!buf[(area.x + 3, area.y)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(area.x + 6, area.y)].symbol(), "b");
        assert_ne!(Some(buf[(area.x + 6, area.y)].bg), sel_style.bg);

        // Terminal app without selection keeps cursor intact.
        app.set_composer_selection(None);
        terminal
            .draw(|frame| draw(frame, &mut app, Rect::new(0, 0, 40, 6)))
            .unwrap();
        assert!(app.composer_view.cursor.is_some());
    }

    #[test]
    fn app_clears_composer_selection_on_focus_modal_room_and_session_transitions() {
        let mut app = App::demo();
        app.composer.set_text("hello world");

        // Rejected when Composer is not focused.
        app.focus = Pane::Timeline;
        app.set_composer_selection(Some((0, 5)));
        assert_eq!(app.composer.selection(), None);

        // Accepted when Composer is focused and uncovered.
        app.focus = Pane::Composer;
        app.set_composer_selection(Some((0, 5)));
        assert_eq!(app.composer.selection(), Some((0, 5)));

        // Cleared on FocusLost.
        app.on_event(crate::input::InputEvent::FocusLost);
        assert_eq!(app.composer.selection(), None);

        // Cleared when changing focus away from Composer.
        app.set_composer_selection(Some((0, 5)));
        app.perform(Action::Focus(Pane::Timeline));
        assert_eq!(app.composer.selection(), None);

        // Cleared when opening help.
        app.perform(Action::Focus(Pane::Composer));
        app.set_composer_selection(Some((0, 5)));
        app.perform(Action::ToggleHelp);
        assert!(app.help_open);
        assert_eq!(app.composer.selection(), None);
        app.set_composer_selection(Some((0, 5)));
        assert_eq!(app.composer.selection(), None);
        app.perform(Action::ToggleHelp);

        // Cleared when opening a modal.
        app.set_composer_selection(Some((0, 5)));
        app.perform(Action::OpenEmoji);
        assert!(app.modal.is_some());
        assert_eq!(app.composer.selection(), None);
        app.on_event(crate::input::InputEvent::Key(crate::input::KeyEvent::new(
            crate::input::KeyCode::Esc,
            crate::input::KeyModifiers::NONE,
        )));

        // Cleared on LoggedOut and NeedLogin.
        app.perform(Action::Focus(Pane::Composer));
        app.composer.set_text("hello world");
        app.set_composer_selection(Some((0, 5)));
        app.on_matrix(crate::matrix::MatrixEvent::LoggedOut);
        assert_eq!(app.composer.selection(), None);

        app.composer.set_text("hello world");
        app.set_composer_selection(Some((0, 5)));
        app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
        assert_eq!(app.composer.selection(), None);
    }
}
