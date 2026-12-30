//! Lines between the title and the messages: a call, a room that was replaced by another one, someone's
//! new identity, a view of older messages. Each takes its rows from the top, and the messages get what
//! is left.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::Action;
use crate::app::App;
use crate::model::Room;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::{Button, HitId, HitMap};
use crate::ui::identity;
use crate::ui::pills::{Pill, pill_row};

/// Human-readable banner wording for an active room call.
fn format_call_banner(participants: usize) -> String {
    match participants {
        1 => "call in progress · 1 person".to_owned(),
        n => format!("call in progress · {n} people"),
    }
}

/// A line over the messages.
#[derive(Default)]
struct Banner {
    text: String,
    /// The buttons at its right end.
    pills: Vec<Pill<'static>>,
    /// With fewer columns than these left for the text, the buttons stand alone.
    least: u16,
    /// What a click anywhere on the line does.
    hit: Option<HitId>,
}

/// Draws the lines that stand over the messages of the room at `open`, one under the other, and gives
/// what is left of `area`: possibly nothing.
pub(super) fn draw_banners(frame: &mut Frame, app: &mut App, open: usize, area: Rect) -> Rect {
    let mut left = area;
    let Some(room) = app.rooms.get(open) else {
        return left;
    };
    // An invitation has no messages to say anything about: only a call that rings is shown over it.
    let pending = room.is_pending();
    let under_way = || (!pending).then(|| call_under_way(room)).flatten();
    let call = ringing(app, room).or_else(under_way);
    let replaced = (!pending)
        .then(|| app.replaced_banner())
        .flatten()
        .map(replaced);
    let older = (!pending && app.timeline.detached).then(|| older_messages(app));
    for banner in [call, replaced].into_iter().flatten() {
        if let Some(rect) = cut(&mut left, 1) {
            banner.draw(frame, &mut app.hits, &app.theme, rect);
        }
    }
    // Someone's identity changed: said above the messages, never in the way of sending.
    if !pending && let Some(banner) = app.identities.banner(&room.id) {
        let rows = identity::banner_rows(banner, left.width, left.height);
        if let Some(rect) = cut(&mut left, rows) {
            identity::draw_banner(frame, &mut app.hits, &app.theme, rect, banner);
        }
    }
    if let Some(banner) = older
        && let Some(rect) = cut(&mut left, 1)
    {
        banner.draw(frame, &mut app.hits, &app.theme, rect);
    }
    left
}

/// Takes `rows` rows from the top of `left`; `None` where it has none any more.
fn cut(left: &mut Rect, rows: u16) -> Option<Rect> {
    if left.height == 0 {
        return None;
    }
    let taken = Rect {
        height: rows,
        ..*left
    };
    left.y += rows;
    left.height = left.height.saturating_sub(rows);
    Some(taken)
}

/// A call that rings, here or in another room.
fn ringing(app: &App, room: &Room) -> Option<Banner> {
    let ring = app.ringing_call.as_ref()?;
    let text = if ring.room_id == room.id {
        format!(" Incoming call from {}", ring.caller)
    } else {
        format!(" Incoming call from {} in {}", ring.caller, ring.room_name)
    };
    let decline = Pill::new(" Decline ", HitId::Do(Action::DeclineCall));
    Some(Banner {
        text,
        pills: vec![open_call(), decline],
        ..Banner::default()
    })
}

/// A call that people of the room are in.
fn call_under_way(room: &Room) -> Option<Banner> {
    (room.call_participants > 0).then(|| Banner {
        text: format!(" {}", format_call_banner(room.call_participants)),
        pills: vec![open_call()],
        ..Banner::default()
    })
}

fn open_call() -> Pill<'static> {
    Pill::new(" Open call ", HitId::Do(Action::OpenCall))
}

/// A room replaced by another one says so and, where it names a room, leads there (`go`).
fn replaced((text, go): (String, bool)) -> Banner {
    let pill = Pill::new(" Go to new room ", HitId::Do(Action::GoToNewRoom));
    Banner {
        text,
        pills: if go { vec![pill] } else { Vec::new() },
        // A few letters of the text, or none.
        least: 8,
        hit: None,
    }
}

/// The view is among older messages: a click leads back to the newest one.
fn older_messages(app: &App) -> Banner {
    let new_note = if app.timeline.detached_new > 0 {
        format!(" · {} new", app.timeline.detached_new)
    } else {
        String::new()
    };
    let text = match app.keymap.jump_to_newest_label() {
        Some(key) => format!(" viewing older messages{new_note} · {key} / click to return to now"),
        None => format!(" viewing older messages{new_note} · click to return to now"),
    };
    Banner {
        text,
        hit: Some(HitId::Button(Button::JumpToNewest)),
        ..Banner::default()
    }
}

impl Banner {
    /// Draws the line into the one row of `rect`: its text, and its buttons at the right end; on a
    /// narrow screen the buttons alone.
    fn draw(&self, frame: &mut Frame, hits: &mut HitMap, theme: &Theme, rect: Rect) {
        if let Some(hit) = self.hit {
            hits.add(rect, hit);
        }
        let text = |columns: u16| {
            let text = truncate(&self.text, columns.into());
            Line::from(Span::styled(text, theme.style(Role::Banner)))
        };
        if self.pills.is_empty() {
            frame.render_widget(text(rect.width), rect);
            return;
        }
        let labels: usize = self.pills.iter().map(|pill| width(pill.label)).sum();
        let buttons = (labels + self.pills.len() - 1) as u16;
        if rect.width < buttons + self.least {
            pill_row(frame, hits, theme, rect, &self.pills);
            return;
        }
        let right_pad = u16::from(rect.width >= buttons + self.least + 3);
        let at = Rect {
            x: rect.right() - right_pad - buttons,
            width: buttons,
            ..rect
        };
        let before = Rect {
            width: at.x - rect.x,
            ..rect
        };
        frame.render_widget(text(before.width.saturating_sub(1)), before);
        pill_row(frame, hits, theme, at, &self.pills);
    }
}

#[cfg(test)]
mod tests;
