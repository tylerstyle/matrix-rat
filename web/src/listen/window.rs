//! The life of the window and of its page: a page in the background that the browser freezes and
//! wakes up again. What the app does then is in `crate::shell` (`window.rs`) and `crate::lock`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::listener::Listener;
use crate::shell::Shell;
use crate::{dom, lock};

/// The page being frozen and waking up again (`freeze` and `resume` of the document), listened
/// for until [`Self::clear`].
#[derive(Default)]
pub(crate) struct LifecycleWatch {
    active: RefCell<Option<[Listener; 2]>>,
}

impl LifecycleWatch {
    pub(crate) fn install(&self, shell: &Rc<Shell>) -> Result<(), &'static str> {
        self.clear();
        let document = dom::document().ok_or("no document")?;
        let listen = |kind, act: fn(&Rc<Shell>)| {
            let weak = Rc::downgrade(shell);
            Listener::new(&document, kind, move |_| {
                if let Some(shell) = weak.upgrade() {
                    act(&shell);
                }
            })
        };
        let listeners = [
            listen("freeze", lock::on_freeze)?,
            listen("resume", lock::on_resume)?,
        ];
        *self.active.borrow_mut() = Some(listeners);
        Ok(())
    }

    pub(crate) fn clear(&self) {
        self.active.take();
    }
}
