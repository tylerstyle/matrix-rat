//! Where the view stands among the rows of the room.
//!
//! The app counts from the end: `TimelineState::scroll` is how many rows the view is above the newest
//! one, so a view at the end stays there when messages come. Before each frame that number is fitted to
//! the rows and the height there are now, and a message that is to be shown is brought into view.

use crate::app::TimelineState;
use crate::model::{Message, MsgKind};

use super::row::Row;

/// Pins the view to a message while the rows around it change: new messages below,
/// a picture whose size becomes known, another width.
#[derive(Clone)]
pub(super) struct Anchor {
    /// The message the bottom row of the view belonged to.
    id: String,
    /// Rows of that message below the bottom row of the view.
    below: usize,
    /// The scroll position this was recorded at.
    scroll: usize,
}

/// Hand-written: which message it is stays out of logs.
impl std::fmt::Debug for Anchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anchor")
            .field("below", &self.below)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

impl Anchor {
    /// Remembers the row at `bottom`, the last one in a view that is scrolled up by `scroll`. `None`
    /// for a row whose message has no id to find it by.
    pub(super) fn at(
        bottom: usize,
        rows: &[Row],
        messages: &[Message],
        scroll: usize,
    ) -> Option<Self> {
        let source = rows.get(bottom)?.source;
        let id = messages.get(source)?.id.clone();
        let below = rows[bottom + 1..]
            .iter()
            .take_while(|row| row.source == source)
            .count();
        (!id.is_empty()).then_some(Self { id, below, scroll })
    }

    /// How far the view has to be scrolled up for the same row to be at its bottom again, now that the
    /// room has other `rows`. `scroll`: where the view is; what the user scrolled since the row was
    /// remembered still counts. `None` if its message is gone.
    pub(super) fn hold(&self, rows: &[Row], messages: &[Message], scroll: usize) -> Option<usize> {
        let at = messages.iter().position(|m| m.id == self.id)?;
        let last = rows.iter().rposition(|row| row.source == at)?;
        let first = rows.iter().position(|row| row.source == at)?;
        let bottom = last.saturating_sub(self.below).max(first);
        let pinned = rows.len() - 1 - bottom;
        Some(pinned.saturating_add(scroll).saturating_sub(self.scroll))
    }
}

/// Fits `view` to `rows` and to a view of `height` rows, and does what it was asked to show: the "new"
/// line, the selected message. `covered`: how many rows at the top something lies over (the find bar).
/// Gives the first row in view, and notes in `view` whether older or newer messages are wanted.
pub(super) fn place_view(
    view: &mut TimelineState,
    rows: &[Row],
    messages: &[Message],
    height: usize,
    covered: usize,
) -> usize {
    let max_scroll = rows.len().saturating_sub(height);
    // Height changed since the last draw (resize, phone keyboard, composer or banner
    // height change): fit the scroll position to the new height once, keeping the
    // selected message in view if it was visible before (and leaving a view that
    // follows the newest or scrolled away from selection where it is).
    let height_changed = view.page != 0 && view.page != height;
    let keep_selected = height_changed && view.selected_in_view;
    view.drawn = true;
    view.view_full = rows.len() > height;
    view.page = height;
    view.scroll = view.scroll.min(max_scroll);
    // The "new" line goes to the top of the view when what is below it does not
    // fit; when it does, the newest message stays at the bottom.
    if std::mem::take(&mut view.reveal_unread)
        && let Some(line) = unread_line(rows, messages)
    {
        view.scroll = max_scroll - line.min(max_scroll);
    }
    let reveal = std::mem::take(&mut view.reveal_selected) || keep_selected;
    if reveal
        && let Some(selected) = view.selected
        && let Some(first) = rows.iter().position(|row| row.msg == Some(selected))
        && let Some(last) = rows.iter().rposition(|row| row.msg == Some(selected))
    {
        let covered = covered.min(height.saturating_sub(1));
        let mut top = max_scroll - view.scroll;
        if first < top + covered {
            top = first.saturating_sub(covered);
        } else if last >= top + height {
            // The end of a message that is higher than the view matters less than its beginning.
            top = (last + 1 - height).min(first);
        }
        view.scroll = max_scroll - top.min(max_scroll);
    }
    let top = max_scroll - view.scroll;
    // Showing the oldest loaded row: more history is wanted.
    view.want_older = top == 0;
    view.at_top = top == 0;
    // Showing the newest loaded row in a detached slice: more forward history is wanted.
    view.want_newer = view.detached && !view.reached_end && view.scroll == 0;
    top
}

/// The row of the line that says from where on messages are new.
fn unread_line(rows: &[Row], messages: &[Message]) -> Option<usize> {
    let at = messages
        .iter()
        .position(|m| m.kind == MsgKind::ReadMarker)?;
    rows.iter().position(|row| row.source == at)
}

#[cfg(test)]
mod tests;
