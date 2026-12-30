//! The timeline: the messages of the open room, from its title to the scrollbar.
//!
//! Each message is laid out into rows of one line each. The rows of a room are kept from frame
//! to frame, and only the messages that changed are laid out again. A frame is drawn in the order in
//! which [`draw`] names its parts: what stands around the messages, the rows in view, and what lies
//! over them.
//!
//! | File | What is in it |
//! |---|---|
//! | **A message's rows** | |
//! | `lay.rs` | what all messages are laid out with alike, and what comes of it |
//! | `flow.rs` | what a message takes from those before it: a new day, its sender's name |
//! | `message.rs` | the rows of one message, from top to bottom, and those that need no file of their own |
//! | `row.rs` | one row |
//! | `header.rs` | the row that names the sender, with time and date |
//! | `text.rs` | the text, with its links, custom emoji and the label that copies code |
//! | `marker.rs` | what stands after the text: "(edited)", "sending", "not sent" |
//! | `picture.rs` | rows that are kept free for a picture or for emoji, and what is painted over them |
//! | `sound.rs` | the rows of a voice message that change while it plays |
//! | `poll.rs`, `preview.rs`, `reactions.rs` | a poll, the preview of a link, the chips of the reactions |
//! | `notes.rs` | transcripts and translations under a message, and the buttons that ask for them |
//! | `receipts.rs` | who has read up to where, at the end of a row |
//! | **Kept from frame to frame** | |
//! | `cache.rs` | the kept rows, and what they depend on |
//! | `memo.rs` | which messages are as they were, so that their rows are kept |
//! | **A frame** | |
//! | `title.rs` | the pane's frame: its title, the way out of a thread, who is typing |
//! | `banners.rs` | lines over the messages: a call, a replaced room, a new identity, older messages |
//! | `empty.rs` | what the pane says where it has no messages |
//! | `place.rs` | where the view stands among the rows |
//! | `view.rs` | the rows in view are drawn, with the clicks on them |
//! | `wanted.rs` | what the messages in view still lack is asked for |
//! | `corners.rs` | over the messages: pills in the corners, the scrollbar |
//! | **Tests only** | |
//! | `changes.rs` | what stands next to a message whose change waits or was refused |
//! | `samples.rs` | a room with one of everything that messages are laid out from |

mod banners;
mod cache;
#[cfg(test)]
mod changes;
mod corners;
mod empty;
mod flow;
mod header;
mod lay;
mod marker;
mod memo;
mod message;
mod notes;
mod picture;
mod place;
mod poll;
mod preview;
mod reactions;
mod receipts;
mod row;
#[cfg(test)]
pub(crate) mod samples;
mod sound;
mod text;
mod title;
mod view;
mod wanted;

use picture::Over;
use place::place_view;
use ratatui::Frame;
use ratatui::layout::Rect;
use view::{InView, draw_rows};

use crate::app::App;
use crate::modal::Modal;

#[cfg(test)]
pub(crate) use cache::COLOUR_TRIES;
pub use cache::RowCache;
#[cfg(test)]
pub(crate) use cache::kept_rows;
pub(crate) use cache::outdated_by_drawing;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use cache::outdated_row;

/// Draws the timeline into `area`. `popup`: where the completion popup goes over it
/// later in this frame.
pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, popup: Option<Rect>) {
    let Some(open) = app.open_index().filter(|open| *open < app.rooms.len()) else {
        empty::draw_no_room(frame, app, area);
        return;
    };
    let inner = title::draw_frame(frame, app, open, area);
    if inner.width < 2 || inner.height == 0 {
        return;
    }
    let inner = banners::draw_banners(frame, app, open, inner);
    if inner.height == 0 {
        return;
    }
    // (A borrow of the list of rooms alone: the rest of the app is written to below.)
    let room = &app.rooms[open];
    let theme = &app.theme;
    if room.is_pending() {
        empty::draw_pending(frame, &mut app.hits, theme, room, inner);
        return;
    }
    if room.messages.is_empty() {
        empty::draw_no_messages(frame, app, inner);
        return;
    }

    // The last column is kept free for the scrollbar.
    let content = Rect::new(inner.x, inner.y, inner.width - 1, inner.height);
    let mut cache = cache::current_rows(app, open, content.width.into());
    let messages = &app.rooms[open].messages;
    // The find bar lies over the top rows; a found message goes below it.
    let covered = match app.modal {
        Some(Modal::Search(_)) => 4,
        _ => 0,
    };
    let height = content.height.into();
    let top = place_view(&mut app.timeline, &cache.rows, messages, height, covered);
    let seen = InView::new(&cache.rows, content, top);
    draw_rows(frame, app, open, &seen);

    // The pills are drawn last, but pictures must know where they will be.
    let pills = corners::corner_pills(app, content, app.timeline.scroll);
    let covered = super::image::background_covered(app);
    if app.platform().is_browser() && !covered {
        let bounds = frame.area();
        for (rect, ..) in &pills {
            super::push_overlay_cutout(&mut app.overlay_cutouts, bounds, *rect);
        }
    }
    let over = Over::new(covered, pills.iter().map(|pill| pill.0).chain(popup));
    picture::draw_pictures(frame, app, open, &seen, &over);
    picture::keep_big_emoji(frame, app, &seen);
    picture::draw_emotes(frame, app, &seen, &over);
    wanted::ask(app, open, &seen, &cache);
    corners::draw_scrollbar(frame, &app.theme, inner, &seen);
    corners::draw_pills(frame, &mut app.hits, &app.theme, pills);

    // Kept for the next frame.
    cache.anchor = seen.anchor(&app.timeline, &app.rooms[open].messages);
    cache.just_drawn = true;
    app.row_cache = Some(cache);
}

#[cfg(test)]
mod tests;
