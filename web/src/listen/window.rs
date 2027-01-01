//! The life of the window and of its page: it has the focus or not, is seen or hidden, goes and
//! comes back, and is frozen by the browser in the background. What the app does then is in
//! `crate::shell` (`window.rs`) and `crate::lock`.

use std::cell::RefCell;
use std::rc::Rc;

use matrix_rat_engine::engine::InputEvent;
use wasm_bindgen::JsCast;
use web_sys::{BeforeUnloadEvent, Document, Event, PageTransitionEvent, Window};

use super::pointers::Pointers;
use crate::listener::{Listener, NotAdded, on, with};
use crate::shell::{Shell, Work};
use crate::{dom, encode_dom, lock};

pub(super) fn install(
    shell: &Rc<Shell>,
    window: &Window,
    document: &Document,
    pointers: &Rc<Pointers>,
) -> Result<(), NotAdded> {
    // The window's focus, for the engine's notices and read receipts.
    on(
        window,
        "focus",
        with(shell, |shell, _: &Event| {
            shell.set_window_focused(true);
            shell.run(Work::Input(InputEvent::FocusGained));
            shell.close_open_room_notifications();
        }),
    )?;
    on(window, "blur", {
        let pointers = pointers.clone();
        with(shell, move |shell, _: &Event| {
            shell.set_window_focused(false);
            focus_lost(shell, &pointers);
        })
    })?;
    on(document, "visibilitychange", {
        let (document, pointers) = (document.clone(), pointers.clone());
        with(shell, move |shell, _: &Event| {
            visibility_changed(shell, &document, &pointers);
        })
    })?;

    // Save the active draft immediately, leave those that are not stored yet to the next page, and
    // clear any typed secret before the page suspends into the back-forward cache or unloads.
    on(window, "pagehide", with(shell, page_goes))?;
    // A listener of its own, after the one above: between the two the worker has its turn,
    // and mostly begins the save of the draft that was asked for there, which may then finish.
    // Mostly, not always: while it waits for something else, the save comes after this and is
    // refused in a page that goes into the back-forward cache, or that has no Web Locks. Nor need a
    // save that was begun be done before the page is gone. The next page has the draft all the
    // same: what the store has not confirmed was left to it (`Shell::leave_drafts`), before the
    // login goes to another page here. The page loads anew when it is shown again, in any case
    // (`dom::reload_when_shown_again`).
    on(window, "pagehide", |event| {
        lock::on_pagehide(is_persisted(&event));
    })?;

    // Android Back button: clear any stale sentinel from a reload-while-overlay-open,
    // then dismiss the topmost overlay when our single history sentinel is popped.
    dom::clear_stale_overlay_history_sentinel();
    on(
        window,
        "popstate",
        with(shell, |shell, event| {
            shell.on_popstate(dom::is_overlay_history_event(event));
        }),
    )?;

    // Returning from background or regaining connectivity nudges sync (at most once per 2 s).
    on(
        window,
        "online",
        with(shell, |shell, _: &Event| shell.nudge_sync()),
    )?;
    // That there is no network can be relied on, unlike that there is one: the server need not
    // be reachable for `online`.
    on(
        window,
        "offline",
        with(shell, |shell, _: &Event| shell.network_gone()),
    )?;
    on(
        window,
        "pageshow",
        with(shell, |shell, event| {
            shell.resume_after_pageshow();
            if !is_persisted(event) {
                shell.nudge_sync();
            }
        }),
    )?;
    on(window, "beforeunload", with(shell, before_unload))
}

/// Whether the page goes into the back-forward cache, or comes out of it.
fn is_persisted(event: &Event) -> bool {
    event
        .dyn_ref::<PageTransitionEvent>()
        .is_some_and(PageTransitionEvent::persisted)
}

/// The app is told, and nothing stays held, neither by a pointer nor on the key bar.
fn focus_lost(shell: &Rc<Shell>, pointers: &Pointers) {
    pointers.release_all();
    let _ = shell.clear_latched();
    shell.run(Work::Input(InputEvent::FocusLost));
}

fn visibility_changed(shell: &Rc<Shell>, document: &Document, pointers: &Pointers) {
    if document.hidden() {
        shell.set_document_hidden(true);
        shell.pause_video();
        shell.run(Work::StopRecording);
        focus_lost(shell, pointers);
        shell.run(Work::FlushDraft);
    } else {
        let focused = document.has_focus().unwrap_or(false);
        shell.set_document_hidden(false);
        shell.set_window_focused(focused);
        shell.close_open_room_notifications();
        shell.nudge_sync();
        if focused {
            shell.run(Work::Input(InputEvent::FocusGained));
        }
    }
}

fn page_goes(shell: &Rc<Shell>, _: &Event) {
    if shell.stopped() {
        return;
    }
    // The page goes (or into the back-forward cache): its sound stops and
    // its `Blob`s go. A locked screen is no `pagehide`: there it plays on.
    shell.pause_animations_for_pagehide();
    shell.stop_audio(true);
    shell.close_video_and_notify(true);
    encode_dom::terminate();
    shell.close_emoji_and_notify();
    shell.cancel_recording_and_notify();
    shell.run(Work::FlushDraft);
    shell.leave_drafts();
    shell.field().wipe_secret();
}

/// Leaving the page while a send is on its way loses it, and so it does the rest that
/// `App::reload_loses` names, such as files that wait to be sent or a recovery key that
/// is shown: the browser asks first.
fn before_unload(shell: &Rc<Shell>, event: &Event) {
    // The draft goes to the store now, not only at `pagehide`: on a reload or
    // a navigation the page runs on while the next one loads, time for the store's
    // write; at `pagehide` the page is about to go, and a write begun then may not
    // be finished. (What is not by then is left to the next page, `Shell::leave_drafts`.)
    if !shell.stopped() {
        shell.run(Work::FlushDraft);
    }
    if !shell.stopped()
        && shell.reload_held()
        && let Some(event) = event.dyn_ref::<BeforeUnloadEvent>()
    {
        event.prevent_default();
        // Older browsers ask only with a return value set.
        event.set_return_value("");
    }
}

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
