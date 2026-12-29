//! Drawing pictures: between the messages, small ones (room pictures, custom emoji),
//! and in the full-window viewer.
//!
//! In here is what goes for all of them: when they are held back, how an encoded picture is
//! put into the frame, and the look at the finished frame ([`verify`]).
//!
//! | File | Holds |
//! |---|---|
//! | `inline.rs` | a picture between the messages, its badges, and what stands there before it comes |
//! | `small.rs` | the pictures of rooms and people, and custom emoji |
//! | `viewer.rs` | one picture in the whole window |
//! | `cleared.rs` | the cells under a picture of the browser |

mod cleared;
mod inline;
mod small;
mod viewer;

use ratatui::Frame;
use ratatui::layout::Rect;
#[cfg(not(target_family = "wasm"))]
use ratatui::style::Color;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};

use self::cleared::{is_cleared_avatar_cell, restore_cleared_cells};
use crate::app::App;
use crate::images::Encoded;
use crate::theme::Theme;

pub use self::inline::{Inline, draw_inline};
pub(super) use self::small::draw_emote_clipped;
pub use self::small::{Avatar, avatar_tile, draw_avatar, draw_emote};
pub use self::viewer::draw_viewer;

/// Whether the open popup hides every picture behind it. The message menu and standalone
/// Quick-React Pill do not in the browser: they dim nothing and punch CSS `clip-path`
/// cutouts out of `#avatars` (`add_overlay_cutout`, as for the completion popup and
/// timeline corner pills). Nor does the emoji picker there: it is an element of the page
/// above the pictures and their dimming, and draws nothing into the grid. In the terminal a
/// picture sent where something is drawn over it never arrives, so there they, like every
/// popup, keep untransmitted images back.
fn modal_hides_pictures(app: &App) -> bool {
    use crate::modal::Modal;

    match &app.modal {
        Some(Modal::Menu(_) | Modal::QuickReact(_) | Modal::Emoji(_)) => {
            !app.platform().is_browser()
        }
        Some(_) => true,
        None => false,
    }
}

/// Whether the pictures of the room list, the timeline and the composer are held back
/// this frame: a popup that hides them (see `modal_hides_pictures`), the help, the
/// picture viewer or a video played over the chat (in the browser).
pub fn background_covered(app: &App) -> bool {
    modal_hides_pictures(app) || app.help_open || app.images.viewer_open() || app.video_open()
}

/// Puts an encoded picture into the frame, leaving out the first `skip` rows and
/// whatever does not fit into `area`.
#[cfg(not(target_family = "wasm"))]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    let position = SignedPosition {
        x: 0,
        y: -(skip.min(i16::MAX as u16) as i16),
    };
    frame.render_widget(SlicedImage::new(&encoded.protocol, position), area);
    if matches!(encoded.protocol, SlicedProtocol::Halfblocks(_)) && !theme.is_truecolor() {
        // Half blocks are 24-bit colours; bring them down where the terminal has fewer.
        let buffer = frame.buffer_mut();
        let downgrade = |color: Color| {
            if let Color::Rgb(r, g, b) = color {
                theme.color(r, g, b)
            } else {
                color
            }
        };
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.fg = downgrade(cell.fg);
                    cell.bg = downgrade(cell.bg);
                }
            }
        }
    }
}

/// Puts an encoded half-block picture into the frame in the browser, leaving out the
/// first `skip` rows and clipping to `area`.
#[cfg(target_family = "wasm")]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    match &encoded.protocol {
        crate::images::SlicedProtocol::Halfblocks(grid) => {
            grid.render(area, skip, frame.buffer_mut(), theme);
        }
    }
}

/// Runs last in a frame: checks which picture transmissions and cleared browser avatar /
/// picture cells survived whatever was drawn after them, and has the rest of a kitty
/// picture go on beside it.
pub fn verify(frame: &mut Frame, app: &mut App) {
    let cutouts = &app.overlay_cutouts;
    let is_cutout = |x: u16, y: u16| cutouts.iter().any(|c| c.contains(x, y));
    let buffer = frame.buffer_mut();
    app.images.verify(|x, y| {
        buffer
            .cell((x, y))
            .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
    });
    app.images.name_parts(buffer);
    let restored_avatars = app.images.verify_browser_avatars(
        |x, y, fg, bg, modifier| is_cleared_avatar_cell(buffer, x, y, fg, bg, modifier),
        is_cutout,
    );
    restore_cleared_cells(buffer, restored_avatars);
    let restored_pictures = app.images.verify_browser_pictures(
        |x, y, fg, bg, modifier| is_cleared_avatar_cell(buffer, x, y, fg, bg, modifier),
        is_cutout,
    );
    restore_cleared_cells(buffer, restored_pictures);
}

#[cfg(test)]
mod tests;
