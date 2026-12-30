//! The frame of the pane: its title with the room's name and the networks it is bridged to, the way out
//! of a thread, and who is typing.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::{Action, Pane};
use crate::app::App;
use crate::model::Room;
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::HitId;

/// The mouse's way out of a thread, at the right end of the title row.
const BACK: &str = " ← back ";

/// Draws the frame around the messages of the room at `open`, and gives what is inside it.
pub(super) fn draw_frame(frame: &mut Frame, app: &mut App, open: usize, area: Rect) -> Rect {
    let Some(room) = app.rooms.get(open) else {
        return Rect::default();
    };
    let in_thread = app.threads.open.is_some();
    let prefix = room_prefix(room);
    let budget = title_budget(room, in_thread, area.width);
    let title = timeline_title(prefix, &room.name, &room.bridges, in_thread, budget);
    let mut block = crate::ui::pane_block(app, Pane::Timeline, &title);
    if let Some(who) = &room.typing {
        block = block.title_bottom(Line::from(Span::styled(
            format!(" {who} is typing… "),
            app.theme.style(Role::Muted),
        )));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Pane(Pane::Timeline));
    crate::ui::roominfo::title_hit(&mut app.hits, area, &title);
    let back_width = width(BACK) as u16;
    if in_thread && area.width > back_width + width(&title) as u16 + 8 {
        let rect = Rect::new(area.right() - back_width - 2, area.y, back_width, 1);
        frame.render_widget(
            Line::from(Span::styled(BACK, app.theme.style(Role::Pill))),
            rect,
        );
        app.hits.add(rect, HitId::Do(Action::CloseThread));
    }
    inner
}

/// In front of the room's name: a chat with one person, or a room.
fn room_prefix(room: &Room) -> &'static str {
    if room.direct { "@" } else { "#" }
}

/// How many columns the title may take in a pane of `columns`. In the thread of a bridged room the way
/// back gets its place first, if the title still says what it has to.
fn title_budget(room: &Room, in_thread: bool, columns: u16) -> usize {
    // Pane border: 2 corner cells + " 2 " prefix (3) + trailing " " (1) = 6 cells.
    let full = usize::from(columns.saturating_sub(6));
    if !in_thread || room.bridges.is_empty() {
        return full;
    }
    let with_back = usize::from(columns.saturating_sub(width(BACK) as u16 + 9));
    let head_w = width("Thread · ") + width(room_prefix(room));
    let via_w = width(" · via ") + width(&room.bridges.join(", "));
    if with_back >= head_w + via_w + width(&room.name).min(2) {
        with_back
    } else {
        full
    }
}

/// Builds the timeline pane title (`#room`, `@person`, or `Thread · …`), appending
/// ` · via <networks>` for bridged rooms. When the full title does not fit in
/// `max_width`, the room name is shortened first so ` · via …` stays visible.
pub(super) fn timeline_title(
    prefix: &str,
    name: &str,
    bridges: &[String],
    in_thread: bool,
    max_width: usize,
) -> String {
    let head = if in_thread {
        format!("Thread · {prefix}")
    } else {
        prefix.to_owned()
    };
    if bridges.is_empty() {
        return format!("{head}{name}");
    }
    let via = format!(" · via {}", bridges.join(", "));
    let full = format!("{head}{name}{via}");
    if width(&full) <= max_width {
        return full;
    }
    let head_w = width(&head);
    let via_w = width(&via);
    let min_name = width(name).min(2);
    if head_w + via_w + min_name <= max_width {
        let name_budget = max_width - head_w - via_w;
        return format!("{head}{}{via}", truncate(name, name_budget));
    }
    let short_name = truncate(name, min_name);
    let via_budget = max_width.saturating_sub(head_w + width(&short_name));
    let short_via = truncate(&via, via_budget);
    truncate(&format!("{head}{short_name}{short_via}"), max_width)
}

#[cfg(test)]
mod tests;
