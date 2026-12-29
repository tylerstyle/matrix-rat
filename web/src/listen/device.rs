//! What the browser says of the device and the system's settings, and says again when it changes:
//! how many pixels of the screen make one of the page (another monitor, a zoom), and whether the
//! user wants less motion.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{AddEventListenerOptions, Event, MediaQueryList};

use crate::dom;
use crate::pictures::DprWatchState;
use crate::shell::{Shell, Work};

struct DprListener {
    query: MediaQueryList,
    closure: Closure<dyn FnMut(Event)>,
}

/// Watches `matchMedia("(resolution: <dpr>dppx)")` with a one-shot `change` listener and
/// re-arms with the new DPR whenever it changes (including when a `change` fires after an
/// `A -> B -> A` transition), removing and dropping each old `(MediaQueryList, Closure)`
/// pair so moving across displays or stopping the shell never leaks listeners.
#[derive(Default)]
pub(crate) struct DprWatch {
    state: Cell<DprWatchState>,
    active: RefCell<Option<DprListener>>,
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
        let options = AddEventListenerOptions::new();
        options.set_once(true);
        let weak = Rc::downgrade(shell);
        let closure = Closure::<dyn FnMut(Event)>::new(move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.on_dpr_media_change();
            }
        });
        if query
            .add_event_listener_with_callback_and_add_event_listener_options(
                "change",
                closure.as_ref().unchecked_ref(),
                &options,
            )
            .is_ok()
        {
            let mut state = self.state.get();
            state.mark_armed(dpr);
            self.state.set(state);
            *self.active.borrow_mut() = Some(DprListener { query, closure });
        }
    }

    pub(crate) fn clear(&self) {
        let mut state = self.state.get();
        state.clear();
        self.state.set(state);
        if let Some(listener) = self.active.borrow_mut().take() {
            let _ = listener.query.remove_event_listener_with_callback(
                "change",
                listener.closure.as_ref().unchecked_ref(),
            );
        }
    }
}

struct MotionListener {
    query: MediaQueryList,
    closure: Closure<dyn FnMut(Event)>,
}

/// Watches `matchMedia("(prefers-reduced-motion: reduce)")` with guaranteed cleanup in
/// [`Self::clear`] and [`Drop`].
#[derive(Default)]
pub(crate) struct MotionWatch {
    active: RefCell<Option<MotionListener>>,
}

impl MotionWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let Some(query) = dom::reduced_motion_query() else {
            return Ok(());
        };
        let weak: Weak<Shell> = Rc::downgrade(shell);
        let closure = Closure::<dyn FnMut(Event)>::new(move |_| {
            if let Some(shell) = weak.upgrade() {
                shell.run(Work::ReducedMotion(dom::prefers_reduced_motion()));
            }
        });
        query
            .add_event_listener_with_callback("change", closure.as_ref().unchecked_ref())
            .map_err(|_| "a listener could not be added")?;
        *self.active.borrow_mut() = Some(MotionListener { query, closure });
        Ok(())
    }

    pub(crate) fn clear(&self) {
        if let Some(listener) = self.active.borrow_mut().take() {
            let _ = listener.query.remove_event_listener_with_callback(
                "change",
                listener.closure.as_ref().unchecked_ref(),
            );
        }
    }
}

impl Drop for MotionWatch {
    fn drop(&mut self) {
        self.clear();
    }
}
