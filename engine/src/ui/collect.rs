//! Drawing the popups of an archive and of catching up: a few sentences that wrap,
//! the "how far back" list, a summary that scrolls, and the buttons, which stay in
//! view at the bottom. Where not all has room, the last line ends with "…".

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::form::{fit_lines, most_rows};
use super::hit::HitId;
use super::modal::{centered, popup};
use super::pills::{Pill, pill_row, rows_of};
use super::text_popup::{TextPopup, room_for_text, text_popup};
use crate::app::App;
use crate::app::collect::{
    ArchivePlace, ArchivePopup, ArchiveStage, CLICK_CLOSE, CLICK_COPY, CLICK_GO, CatchUpPopup,
    CatchUpStage, Of, Popup, count, cut_note, thousands,
};
use crate::collect::{Cut, Span as Stretch};
use crate::files;
use crate::matrix::{ARCHIVE_EVENTS, LAST_EVENTS};
use crate::scroll;
use crate::text::{is_blank, sanitize_line, truncate, wrap_at_spaces};
use crate::theme::{Role, Theme};

/// The popup's width, where the screen has it.
const WIDTH: u16 = 72;
/// The longest room name in a title.
const NAME: usize = 40;

/// The buttons of each stage, with what a click on them is.
type Buttons = &'static [(&'static str, u8)];
const ASK: Buttons = &[(" Write archive ", CLICK_GO), (" Cancel ", CLICK_CLOSE)];
const ASK_BROWSER: Buttons = &[(" Download archive ", CLICK_GO), (" Cancel ", CLICK_CLOSE)];
const CANCEL: Buttons = &[(" Cancel ", CLICK_CLOSE)];
const CLOSE: Buttons = &[(" Close ", CLICK_CLOSE)];
const ASK_NEWEST: Buttons = &[(" Summarise ", CLICK_GO), (" Cancel ", CLICK_CLOSE)];
const SUMMARY: Buttons = &[(" Copy ", CLICK_COPY), (" Close ", CLICK_CLOSE)];

/// A line of a popup: its words, their look, and the row of the "how far back" list it is, if one.
type Row = (String, (Style, Option<u8>));

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, which: &mut Popup) {
    match which {
        Popup::Archive(archive) => draw_archive(frame, app, area, archive),
        Popup::CatchUp(catch_up) => draw_catch_up(frame, app, area, catch_up),
    }
}

/// The columns inside the border and its padding.
fn room(area: Rect) -> usize {
    room_for_text(area, WIDTH).into()
}

/// The buttons of a stage, to be drawn.
fn pills(buttons: Buttons) -> Vec<Pill<'static>> {
    let pill = |(label, click): &(&'static str, u8)| Pill::new(label, HitId::Collect(*click));
    buttons.iter().map(pill).collect()
}

/// `text` as lines of at most `room` columns in the colour of `role`.
fn sentences(theme: &Theme, text: &str, room: usize, role: Role) -> Vec<Row> {
    wrap_at_spaces(text, room.max(8))
        .into_iter()
        .map(|part| (part, (theme.style(role), None)))
        .collect()
}

fn blank() -> Row {
    (String::new(), (Style::default(), None))
}

fn line((text, (style, _)): Row) -> Line<'static> {
    Line::from(Span::styled(text, style))
}

/// Why nothing came of it, after `what` could not be done. On a screen where not all of that has
/// room the reason stands alone: what the window is for its title says, too.
fn failed(theme: &Theme, area: Rect, what: Option<&str>, why: &str) -> Vec<Row> {
    let room = room(area);
    let why = sanitize_line(why);
    let Some(what) = what else {
        return sentences(theme, &why, room, Role::Error);
    };
    let whole = sentences(theme, &format!("{what}: {why}"), room, Role::Error);
    // (Beside them, the one button needs a row.)
    if whole.len() < usize::from(most_rows(area)) || is_blank(&why) {
        return whole;
    }
    sentences(theme, &why, room, Role::Error)
}

fn draw_archive(frame: &mut Frame, app: &mut App, area: Rect, archive: &ArchivePopup) {
    let theme = app.theme.clone();
    let room = room(area);
    let title = format!(
        "Archive {}",
        truncate(sanitize_line(&archive.room_name).trim(), NAME)
    );
    let mut rows: Vec<Row> = Vec::new();
    let (footer, buttons): (&str, Buttons) = match &archive.stage {
        ArchiveStage::Asking => {
            rows.extend(sentences(
                &theme,
                "How far back?",
                room,
                Role::SidebarSection,
            ));
            for (at, span) in archive.spans().iter().copied().enumerate() {
                let chosen = at == archive.selected;
                let mark = if chosen { "● " } else { "○ " };
                let mut label = span.label();
                if span == Stretch::Everything {
                    label = format!("{label}, at most {}", count(ARCHIVE_EVENTS, ""));
                }
                let style = if chosen {
                    theme.style(Role::Text).add_modifier(Modifier::BOLD)
                } else {
                    theme.style(Role::Text)
                };
                for (prefix, part) in super::wrap_choice(mark, &label, room) {
                    rows.push((format!("{prefix}{part}"), (style, Some(at as u8))));
                }
            }
            rows.push(blank());
            rows.extend(sentences(
                &theme,
                "Text only: pictures, files and voice messages are named, not included.",
                room,
                Role::StatusKey,
            ));
            if app.platform.is_browser() {
                rows.extend(sentences(
                    &theme,
                    &format!("Downloaded as Markdown ({}).", archive.file_name),
                    room,
                    Role::Muted,
                ));
                ("↑↓ choose · Enter download · Esc cancel", ASK_BROWSER)
            } else {
                rows.extend(sentences(
                    &theme,
                    &format!(
                        "Written as Markdown to {}, readable only by you. A file that is \
                         there is never overwritten: the new one gets a number.",
                        files::display(&archive.dir.join(&archive.file_name))
                    ),
                    room,
                    Role::Muted,
                ));
                ("↑↓ choose · Enter write · Esc cancel", ASK)
            }
        }
        ArchiveStage::Running { loaded, .. } => {
            rows.extend(sentences(
                &theme,
                &format!("Loading messages… {loaded} so far."),
                room,
                Role::Text,
            ));
            let running_note = if app.platform.is_browser() {
                "The download starts when they are all there. Esc gives it up."
            } else {
                "The file is written when they are all there. Esc gives it up; no file \
                 is left then."
            };
            rows.extend(sentences(&theme, running_note, room, Role::Muted));
            ("Esc cancel", CANCEL)
        }
        ArchiveStage::Done {
            place,
            messages,
            cut,
        } => {
            let headline = match place {
                ArchivePlace::Path(path) => format!(
                    "Archived {} to {}",
                    count(*messages, ""),
                    files::display(path)
                ),
                ArchivePlace::Download(name) => {
                    format!("Archived {} — downloading {name}", count(*messages, ""))
                }
            };
            rows.extend(sentences(&theme, &headline, room, Role::StatusOk));
            if let Some(note) = cut_note(*cut) {
                rows.extend(sentences(&theme, &note, room, Role::StatusKey));
            }
            rows.extend(sentences(
                &theme,
                "Text only: what was sent as pictures, files or voice messages is not in it.",
                room,
                Role::Muted,
            ));
            ("Enter or Esc close", CLOSE)
        }
        ArchiveStage::Failed(why) => {
            let what = "Could not archive the room";
            rows.extend(failed(&theme, area, Some(what), why));
            ("Enter or Esc close", CLOSE)
        }
    };
    draw_rows(frame, app, area, (&title, footer), rows, buttons);
}

/// Draws a window of `rows` and the buttons below them, after a blank row where there is room.
fn draw_rows(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    (title, footer): (&str, &str),
    rows: Vec<Row>,
    buttons: Buttons,
) {
    let labels: Vec<&str> = buttons.iter().map(|(label, _)| *label).collect();
    let button_rows = rows_of(&labels, room_for_text(area, WIDTH));
    let height = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(3 + button_rows);
    let Some(rect) = centered(area, WIDTH, height) else {
        return;
    };
    let inner = popup(frame, app, area, rect, title, footer);
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    // One row at least stays for the rest.
    let button_rows = button_rows.min(inner.height.saturating_sub(2)).max(1);
    let most = inner.height.saturating_sub(button_rows).into();
    let rows = fit_lines(rows, most, inner.width.into());
    for (row, y) in rows.into_iter().zip(inner.y..) {
        let (_, (_, click)) = row;
        let rect = Rect::new(inner.x, y, inner.width, 1);
        crate::ui::draw_line(frame.buffer_mut(), rect, &line(row));
        if let Some(click) = click {
            app.hits.add(rect, HitId::Collect(click));
        }
    }
    let row = Rect {
        y: inner.bottom() - button_rows,
        height: button_rows,
        ..inner
    };
    let theme = app.theme.clone();
    pill_row(frame, &mut app.hits, &theme, row, &pills(buttons));
}

fn draw_catch_up(frame: &mut Frame, app: &mut App, area: Rect, catch_up: &mut CatchUpPopup) {
    let theme = app.theme.clone();
    let room = room(area);
    let title = format!(
        "Catch up on {}",
        truncate(sanitize_line(&catch_up.room_name).trim(), NAME)
    );
    let program = sanitize_line(&catch_up.program);
    // What stays in view, and what scrolls under it.
    let mut head: Vec<Row> = Vec::new();
    let mut body: Vec<Row> = Vec::new();
    let (footer, buttons): (&str, Buttons) = match &catch_up.stage {
        CatchUpStage::Collecting { loaded, .. } => {
            let (what, its) = match catch_up.last {
                Some(1) => ("the last message".to_owned(), "Its"),
                Some(last) => (format!("the last {}", count(last, "")), "Their"),
                None => ("what is unread".to_owned(), "Its"),
            };
            head.extend(sentences(
                &theme,
                &format!("Loading {what}… {loaded} messages looked at."),
                room,
                Role::Text,
            ));
            head.extend(sentences(
                &theme,
                &format!("{its} text is then given to your summary command ({program})."),
                room,
                Role::Muted,
            ));
            ("Esc cancel", CANCEL)
        }
        CatchUpStage::Asking { messages, .. } => {
            head.extend(sentences(
                &theme,
                "Where you stopped reading in this room was not found.",
                room,
                Role::StatusKey,
            ));
            head.extend(sentences(
                &theme,
                &format!(
                    "Summarise the newest {} instead? Some of them you may have read. \
                     Their text is then given to your summary command ({program}).",
                    count(*messages, "")
                ),
                room,
                Role::Text,
            ));
            ("Enter summarise · Esc leave", ASK_NEWEST)
        }
        CatchUpStage::Summarising { messages, .. } => {
            head.extend(sentences(
                &theme,
                &format!(
                    "Waiting for {program} to summarise {}…",
                    count(*messages, "")
                ),
                room,
                Role::Text,
            ));
            head.extend(sentences(
                &theme,
                "Esc stops it. Nothing is posted to the room.",
                room,
                Role::Muted,
            ));
            ("Esc cancel", CANCEL)
        }
        CatchUpStage::Done {
            summary,
            messages,
            cut,
            of,
        } => {
            let what = summarised(*messages, *cut, *of, &program);
            head.extend(sentences(&theme, &what, room, Role::SidebarSection));
            head.extend(sentences(
                &theme,
                "Only you see this; nothing was posted to the room.",
                room,
                Role::Muted,
            ));
            head.push(blank());
            for line in summary.lines() {
                body.extend(sentences(&theme, &sanitize_line(line), room, Role::Text));
            }
            ("↑↓ scroll · c copy · Esc close", SUMMARY)
        }
        CatchUpStage::Nothing => {
            let nothing = match catch_up.last {
                Some(_) => "No messages were found in this room.",
                None => "Nothing is unread in this room.",
            };
            head.extend(sentences(&theme, nothing, room, Role::Text));
            ("Enter or Esc close", CLOSE)
        }
        CatchUpStage::NothingInNewest => {
            head.extend(sentences(
                &theme,
                &format!(
                    "No messages were found in the newest {} events of this room; catching \
                     up looks no further back.",
                    thousands(LAST_EVENTS)
                ),
                room,
                Role::Text,
            ));
            ("Enter or Esc close", CLOSE)
        }
        CatchUpStage::Failed { what, why } => {
            head.extend(failed(&theme, area, *what, why));
            ("Enter or Esc close", CLOSE)
        }
    };
    if body.is_empty() {
        // The summary that comes starts at its first line, whatever was pressed until then.
        catch_up.lines = scroll::Text::default();
        return draw_rows(frame, app, area, (&title, footer), head, buttons);
    }
    let lines = |rows: Vec<Row>| rows.into_iter().map(line).collect();
    let show = TextPopup {
        width: WIDTH,
        title: &title,
        footer,
        head: lines(head),
        text: lines(body),
        pills: pills(buttons),
    };
    text_popup(frame, app, area, &mut catch_up.lines, show);
}

/// What a summary is of: `messages` of what `of` says, by `program`; `cut`: there
/// were more than a summary holds, and these are the newest.
fn summarised(messages: usize, cut: bool, of: Of, program: &str) -> String {
    match (of, cut) {
        (Of::Unread, false) => {
            format!("Summary of {}, by {program}.", count(messages, "unread"))
        }
        (Of::Unread, true) => format!(
            "Summary of the newest {} (there are more), by {program}.",
            count(messages, "unread")
        ),
        (Of::Newest, _) => format!(
            "Summary of the newest {}, read or not, by {program}.",
            count(messages, "")
        ),
        (Of::Last { .. }, true) => format!(
            "Summary of the newest {} (the text of more is too long for one summary), \
             by {program}.",
            count(messages, "")
        ),
        (Of::Last { asked, stopped }, false) => {
            let fewer = if messages >= asked {
                String::new()
            } else {
                match stopped {
                    None => " (the room has no more)".to_owned(),
                    Some(Cut::LoadFailed) => " (older ones could not be loaded)".to_owned(),
                    // The bound, not a claim that the room has more: its first message
                    // may lie just past it.
                    Some(Cut::Limit) => format!(
                        " (catching up looks no further back than the room's newest {} \
                         events)",
                        thousands(LAST_EVENTS)
                    ),
                    // Only an archive is cut by its size; said plainly should it come here.
                    Some(Cut::Size) => " (the older ones did not fit)".to_owned(),
                }
            };
            format!(
                "Summary of the last {}{fewer}, by {program}.",
                count(messages, "")
            )
        }
    }
}
