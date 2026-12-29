//! What the `<video>` element says while it plays, the buttons over it, a click beside it, and the
//! end of fullscreen.

use std::rc::Rc;

use wasm_bindgen::JsCast;
use web_sys::{EventTarget, Node};

use super::{VideoOut, current_viewport_pin, document_fullscreen_element};
use crate::shell::{Shell, Work};
use crate::video::Event;
use crate::{dom, listener};

type Handler = fn(&Rc<Shell>, &VideoOut, &web_sys::Event);

impl VideoOut {
    /// Wires media events, overlay buttons, backdrop tap, and fullscreen exit cleanup.
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(out) = shell.video() else {
            return;
        };
        // The app can do without any of these: one that is not added is in the log, the others
        // go on.
        let on = |target: &EventTarget, kind: &'static str, handler: Handler| {
            let weak = Rc::downgrade(shell);
            let _ = listener::on(target, kind, move |event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    handler(&shell, video, &event);
                }
            });
        };

        for (kind, event) in [
            ("loadeddata", Event::LoadedData),
            ("playing", Event::Playing),
            ("pause", Event::Pause),
            ("timeupdate", Event::TimeUpdate),
            ("ended", Event::Ended),
            ("error", Event::Error),
        ] {
            let weak = Rc::downgrade(shell);
            let _ = listener::on(&out.player, kind, move |_| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_video_event(event);
                }
            });
        }
        on(&out.close_btn, "click", |shell, _, event| {
            event.prevent_default();
            shell.on_video_close_click();
        });
        on(&out.download_btn, "click", |shell, _, event| {
            event.prevent_default();
            shell.run(Work::VideoDownload);
        });
        let weak = Rc::downgrade(shell);
        out.overlay.on_click_beside(move || {
            if let Some(shell) = weak.upgrade() {
                shell.on_video_close_click();
            }
        });
        // Keep `last_pin` aligned with ordinary window resizes so closing a video never
        // mistakes an already-handled resize for a viewport change.
        if let Some(window) = dom::window() {
            on(&window, "resize", |_, video, _| {
                video.last_pin.set(current_viewport_pin());
            });
        }
        // The end of the video's own fullscreen in iOS Safari, then that of the Fullscreen API.
        on(&out.player, "webkitendfullscreen", |_, video, _| {
            video.left_fullscreen();
        });
        if let Some(document) = dom::document() {
            on(&document, "fullscreenchange", |_, video, _| {
                if let Some(fs) = document_fullscreen_element() {
                    if video.overlay.contains(Some(&fs)) {
                        video.in_fullscreen.set(true);
                    }
                } else if video.in_fullscreen.replace(false) {
                    video.left_fullscreen();
                }
            });
            let weak = Rc::downgrade(shell);
            let _ = listener::on_nested(&document, "focusin", move |event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    keep_focus_inside(&shell, video, &event);
                }
            });
        }
    }

    /// Puts the page's scroll back to the start and pins the visual viewport again (outside
    /// `draw`), with a `resize` only when the visual viewport's size actually changed.
    fn left_fullscreen(&self) {
        dom::reset_page_scroll();
        self.sync_viewport_if_changed(true);
    }
}

/// Keeps native Tab traversal (so `<video controls>` buttons remain reachable and fullscreen
/// never traps focus), pulling focus back only when `focusin` lands outside the topmost modal
/// overlay while not in fullscreen. `reclaim_focus` calls `.focus()`, which dispatches a nested
/// synchronous `focusin` on `document`.
fn keep_focus_inside(shell: &Shell, video: &VideoOut, event: &web_sys::Event) {
    if shell.stopped() || !shell.video_interactive() || document_fullscreen_element().is_some() {
        return;
    }
    let inside = event
        .target()
        .and_then(|target| target.dyn_into::<Node>().ok())
        .is_some_and(|node| video.overlay.contains(Some(&node)));
    if !inside {
        video.reclaim_focus();
    }
}
