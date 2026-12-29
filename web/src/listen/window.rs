//! The life of the window and of its page: a page in the background that the browser freezes and
//! wakes up again. What the app does then is in `crate::shell` (`window.rs`) and `crate::lock`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Event, EventTarget};

use crate::shell::Shell;
use crate::{dom, lock};

struct LifecycleListeners {
    document: EventTarget,
    on_freeze: Closure<dyn FnMut(Event)>,
    on_resume: Closure<dyn FnMut(Event)>,
}

/// Page Lifecycle `"freeze"` / `"resume"` listeners on `document` with guaranteed cleanup
/// in [`Self::clear`] and [`Drop`] (`A1-8`, `A1-9`).
#[derive(Default)]
pub(crate) struct LifecycleWatch {
    active: RefCell<Option<LifecycleListeners>>,
}

impl LifecycleWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let document: EventTarget = dom::document().ok_or("no document")?.into();
        let on_freeze = {
            let weak: Weak<Shell> = Rc::downgrade(shell);
            Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    lock::on_freeze(&shell);
                }
            })
        };
        let on_resume = {
            let weak: Weak<Shell> = Rc::downgrade(shell);
            Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    lock::on_resume(&shell);
                }
            })
        };
        document
            .add_event_listener_with_callback("freeze", on_freeze.as_ref().unchecked_ref())
            .map_err(|_| "a listener could not be added")?;
        if document
            .add_event_listener_with_callback("resume", on_resume.as_ref().unchecked_ref())
            .is_err()
        {
            let _ = document
                .remove_event_listener_with_callback("freeze", on_freeze.as_ref().unchecked_ref());
            return Err("a listener could not be added");
        }
        *self.active.borrow_mut() = Some(LifecycleListeners {
            document,
            on_freeze,
            on_resume,
        });
        Ok(())
    }

    pub(crate) fn clear(&self) {
        if let Some(listeners) = self.active.borrow_mut().take() {
            let _ = listeners.document.remove_event_listener_with_callback(
                "freeze",
                listeners.on_freeze.as_ref().unchecked_ref(),
            );
            let _ = listeners.document.remove_event_listener_with_callback(
                "resume",
                listeners.on_resume.as_ref().unchecked_ref(),
            );
        }
    }
}

impl Drop for LifecycleWatch {
    fn drop(&mut self) {
        self.clear();
    }
}
