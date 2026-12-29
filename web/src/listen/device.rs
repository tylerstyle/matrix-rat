//! What the browser says of the device and the system's settings, and says again when it changes:
//! whether it is used with a finger, how many pixels of the screen make one of the page (another
//! monitor, a zoom), a light or a dark scheme, and whether the user wants less motion.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use web_sys::Event;

use crate::dom;
use crate::listener::{Listener, NotAdded, on, with};
use crate::pictures::DprWatchState;
use crate::shell::{Shell, Work};

/// The kind of pointer the device has, and its pixels.
pub(super) fn install(shell: &Rc<Shell>) -> Result<(), NotAdded> {
    // Show/hide the engine-drawn key bar and update `#field` presentation if the primary
    // pointer changes (e.g. tablet docking a mouse).
    if let Some(query) = dom::coarse_query() {
        on(
            &query,
            "change",
            with(shell, |shell, _: &Event| {
                shell.update_coarse_pointer(dom::coarse_pointer());
            }),
        )?;
    }
    // Repaint picture canvases when `devicePixelRatio` changes without a viewport resize
    // (window dragged to another monitor, or browser zoom).
    shell.arm_dpr_watch();
    Ok(())
}

/// The system's colour scheme, while the app runs: the theme pairing follows it.
pub(super) fn install_scheme(shell: &Rc<Shell>) -> Result<(), NotAdded> {
    if let Some(query) = dom::light_query() {
        on(
            &query,
            "change",
            with(shell, |shell, _: &Event| {
                shell.run(Work::Scheme(dom::color_scheme()));
            }),
        )?;
    }
    Ok(())
}

/// Watches `matchMedia("(resolution: <dpr>dppx)")` with a one-shot `change` listener and
/// re-arms with the new DPR whenever it changes (including when a `change` fires after an
/// `A -> B -> A` transition), taking each old listener off so moving across displays or
/// stopping the shell never leaks listeners.
#[derive(Default)]
pub(crate) struct DprWatch {
    state: Cell<DprWatchState>,
    active: RefCell<Option<Listener>>,
}

impl DprWatch {
    /// Marks the active one-shot listener as consumed when its `change` event fires so
    /// [`Self::arm`] always registers a fresh listener even if `dpr` bounced back to its
    /// previous value.
    pub(crate) fn on_fired(&self) {
        let mut state = self.state.get();
        state.on_fired();
        self.state.set(state);
    }

    pub(crate) fn arm(&self, shell: &Rc<Shell>) {
        if shell.stopped() {
            self.clear();
            return;
        }
        let dpr = dom::device_pixel_ratio();
        if !self.state.get().needs_arm(dpr) {
            return;
        }
        self.clear();
        let Some(query) = dom::resolution_query(dpr) else {
            return;
        };
        let weak = Rc::downgrade(shell);
        let listener = Listener::once(&query, "change", move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.on_dpr_media_change();
            }
        });
        if let Ok(listener) = listener {
            let mut state = self.state.get();
            state.mark_armed(dpr);
            self.state.set(state);
            *self.active.borrow_mut() = Some(listener);
        }
    }

    pub(crate) fn clear(&self) {
        let mut state = self.state.get();
        state.clear();
        self.state.set(state);
        self.active.take();
    }
}

/// Watches `matchMedia("(prefers-reduced-motion: reduce)")` until [`Self::clear`].
#[derive(Default)]
pub(crate) struct MotionWatch {
    active: RefCell<Option<Listener>>,
}

impl MotionWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let Some(query) = dom::reduced_motion_query() else {
            return Ok(());
        };
        let weak = Rc::downgrade(shell);
        let listener = Listener::new(&query, "change", move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.run(Work::ReducedMotion(dom::prefers_reduced_motion()));
            }
        })?;
        *self.active.borrow_mut() = Some(listener);
        Ok(())
    }

    pub(crate) fn clear(&self) {
        self.active.take();
    }
}
