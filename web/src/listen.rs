//! The page's listeners: our own, never ratzilla's (its listeners sit on the grid, which
//! it replaces on a resize, ratzilla #192; and it has only `keydown` and the mouse).
//! Keys and paste on the document, the pointer, touch and wheel on `#term`, which stays
//! when ratzilla rebuilds the grid inside it; the window's size and focus; the colour
//! scheme (docs/developers/WEB-PHASE-2.md §2).

mod device;
mod field;
mod files;
mod fingers;
mod keys;
mod pointers;
mod viewport;
mod window;

use std::rc::Rc;

use crate::shell::Shell;
use crate::{dom, notify_dom};

pub(crate) use device::{DprWatch, MotionWatch};
pub(crate) use viewport::{ViewportWatch, install_viewport};
pub(crate) use window::LifecycleWatch;

/// Adds them all, each once; the app does not start if one of them is not taken.
///
/// The browser tells the listeners of one event in the order they were added, and for two events
/// that matters:
///
/// - `resize`, of the window and of the visual viewport: [`install_viewport`]'s come first, which
///   bring the page to its new size, then ratzilla's, which measures the grid in it, then the ones
///   here, which take the new grid's measures over. So this runs after the grid was made, and that
///   after [`install_viewport`] (`crate::shell`, `start.rs`).
/// - `pagehide`: the app's own work ends and the draft is stored, then the lock on the storage is
///   given back (both in `window.rs`).
///
/// The others stand in the order they always had. The whole order is in
/// `web/check/smoke/listeners.mjs`, which compares it with what the browser is told.
pub(crate) fn install(shell: &Rc<Shell>) -> Result<(), &'static str> {
    let window = dom::window().ok_or("no window")?;
    let document = dom::document().ok_or("no document")?;
    let term = dom::element("term").ok_or("no #term")?;

    keys::install(shell, &document)?;
    let pointers = pointers::install(shell, &window, &document, &term)?;
    device::install(shell)?;
    field::install(shell, &document)?;
    viewport::install(shell, &window)?;
    window::install(shell, &window, &document, &pointers)?;
    device::install_scheme(shell)?;
    files::install(shell, &document)?;

    // Attach this shell to the page-wide `navigator.serviceWorker` `message` listener
    // installed in `start.rs` so `sw.js`'s `notice-probe` and `notice-click` see it.
    notify_dom::attach_shell(shell);
    Ok(())
}
