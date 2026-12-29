//! Drawing the local crash-note popup (`Modal::CrashNote`): the allowlisted 8-line
//! crash note, the honest local-only OOM-kill caveat, and pinned `[ Copy ]` / `[ Clear ]`
//! buttons below the scrollable body. Works cleanly at 80×24 and phone widths.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::pills::Pill;
use super::text_popup::{TextPopup, room_for_text, text_popup};
use crate::app::App;
use crate::crash::{BROWSER_HINT, NOTE_HEADER, TERMINAL_HINT};
use crate::modal::CrashNotePopup;
use crate::text::{width, wrap_at_spaces};
use crate::theme::{Role, Theme};

/// Popup target width when the screen allows it.
const WIDTH: u16 = 66;
const TITLE: &str = "Last crash note";
const FOOTER: &str = "↑↓ scroll · c copy · h hide · d clear · Esc close";
const COPY: &str = " Copy ";
const HIDE: &str = " Hide ";
const CLEAR: &str = " Clear ";

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, modal: &mut CrashNotePopup) {
    let theme = app.theme.clone();
    let browser = app.platform.is_browser();
    let room = usize::from(room_for_text(area, WIDTH)).max(8);
    let show = TextPopup {
        width: WIDTH,
        title: TITLE,
        footer: FOOTER,
        text: body_lines(&theme, modal, browser, room),
        pills: vec![
            Pill::new(COPY, HitId::CrashNoteCopy),
            Pill::new(HIDE, HitId::CrashNoteHide),
            Pill::new(CLEAR, HitId::CrashNoteClear),
        ],
        ..TextPopup::default()
    };
    text_popup(frame, app, area, &mut modal.lines, show);
}

fn body_lines(
    theme: &Theme,
    modal: &CrashNotePopup,
    browser: bool,
    room: usize,
) -> Vec<Line<'static>> {
    let note = &modal.note;
    let mut out = Vec::new();
    out.push(Line::from(Span::styled(
        NOTE_HEADER,
        theme.style(Role::SidebarSection),
    )));
    let fields: [(&str, &str); 7] = [
        ("version: ", &note.version),
        ("build: ", &note.build),
        ("target: ", &note.target),
        ("platform: ", note.platform_str()),
        ("part: ", note.part.as_str()),
        ("where: ", &note.location),
        ("when: ", &note.when),
    ];
    for (prefix, value) in fields {
        let full = format!("{prefix}{value}");
        if width(&full) <= room {
            out.push(Line::from(vec![
                Span::styled(prefix.to_owned(), theme.style(Role::Muted)),
                Span::styled(value.to_owned(), theme.style(Role::Text)),
            ]));
        } else {
            let prefix_w = width(prefix);
            let value_room = room.saturating_sub(prefix_w).max(8);
            let indent = " ".repeat(prefix_w.min(room.saturating_sub(8)));
            for (idx, part) in wrap_at_spaces(value, value_room).into_iter().enumerate() {
                if idx == 0 {
                    out.push(Line::from(vec![
                        Span::styled(prefix.to_owned(), theme.style(Role::Muted)),
                        Span::styled(part, theme.style(Role::Text)),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::styled(part, theme.style(Role::Text)),
                    ]));
                }
            }
        }
    }
    out.push(Line::default());
    let hint = if browser { BROWSER_HINT } else { TERMINAL_HINT };
    for part in wrap_at_spaces(hint, room) {
        out.push(Line::from(Span::styled(part, theme.style(Role::Muted))));
    }
    out
}
