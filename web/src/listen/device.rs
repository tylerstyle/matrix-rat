//! What the browser says of the device and the system's settings, and says again when it changes:
//! how many pixels of the screen make one of the page (another monitor, a zoom), and whether the
//! user wants less motion.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::dom;
use crate::listener::Listener;
use crate::pictures::DprWatchState;
use crate::shell::{Shell, Work};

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
