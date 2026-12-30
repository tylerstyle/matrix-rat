//! What the pane says where there are no messages to show: no room is open, the open one is an
//! invitation or one we asked to be let into, or nothing of it is loaded.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::{Action, Pane};
use crate::app::App;
use crate::model::{Room, RoomKind};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, HitMap};
use crate::ui::pills::{Pill, pill_row};

/// The whole pane, with no room to show in it.
pub(super) fn draw_no_room(frame: &mut Frame, app: &mut App, area: Rect) {
    let block = crate::ui::pane_block(app, Pane::Timeline, "No room");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Pane(Pane::Timeline));
    let text = if app.initial_sync_pending() {
        " Connecting…"
    } else {
        " No rooms yet."
    };
    let line = Line::from(Span::styled(text, app.theme.style(Role::Muted)));
    crate::ui::draw_line(frame.buffer_mut(), inner, &line);
}

/// A room we are invited to, or asked to join: what it waits for, and the buttons that answer.
pub(super) fn draw_pending(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    room: &Room,
    area: Rect,
) {
    let button = |label, action| Pill::new(label, HitId::Do(action));
    let (prompt, pills) = if room.kind == RoomKind::Invite {
        (
            " You are invited to this room.",
            vec![
                button(" Accept ", Action::AcceptInvite),
                button(" Decline ", Action::DeclineInvite),
            ],
        )
    } else {
        (
            " You asked to join this room — waiting for approval.",
            vec![button(" Withdraw ", Action::WithdrawKnock)],
        )
    };
    let line = Line::from(Span::styled(prompt, theme.style(Role::Muted)));
    crate::ui::draw_line(frame.buffer_mut(), area, &line);
    if area.height > 2 {
        let under = Rect::new(area.x + 1, area.y + 2, area.width - 1, area.height - 2);
        pill_row(frame, hits, theme, under, &pills);
    }
}

/// A room without messages: whether they are still loading. Asks for them too.
pub(super) fn draw_no_messages(frame: &mut Frame, app: &mut App, area: Rect) {
    let view = &mut app.timeline;
    let ready = !view.loading_older && (app.sync.is_none() || view.reached_start);
    // What could not be loaded is not an empty room.
    let failed = !view.loading_older && view.older_failed.is_some();
    let text = if failed {
        " Could not load the messages; trying again soon."
    } else if ready {
        " No messages yet."
    } else {
        " Loading messages…"
    };
    frame.render_widget(
        Line::from(Span::styled(text, app.theme.style(Role::Muted))),
        area,
    );
    // Ask for history: an empty view may just not have loaded any yet.
    view.want_older = true;
    view.at_top = true;
    view.want_newer = false;
    view.view_full = false;
    if ready {
        // Nothing visible exists (e.g. an empty room or all messages ignored),
        // so treat the frame as drawn to let unread/read-marker settling finish.
        view.drawn = true;
    }
}
