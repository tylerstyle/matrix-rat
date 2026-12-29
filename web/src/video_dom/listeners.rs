//! What the `<video>` element says while it plays, the buttons over it, a click beside it, and the
//! end of fullscreen.

use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::Node;

use super::{VideoOut, current_viewport_pin, document_fullscreen_element};
use crate::dom;
use crate::shell::{Shell, Work};
use crate::video::Event;

impl VideoOut {
    /// Wires media events, overlay buttons, backdrop tap, and fullscreen exit cleanup.
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(out) = shell.video() else {
            return;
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
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_video_event(event);
                }
            });
            if out
                .player
                .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
                .is_err()
            {
                dom::log_kind("a video listener could not be added");
            }
            closure.forget();
        }

        // Close button inside overlay header.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                ev.prevent_default();
                if let Some(shell) = weak.upgrade() {
                    shell.on_video_close_click();
                }
            });
            let _ = out
                .close_btn
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // "Download original" button inside overlay footer.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                ev.prevent_default();
                if let Some(shell) = weak.upgrade() {
                    shell.run(Work::VideoDownload);
                }
            });
            let _ = out
                .download_btn
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // Tap/click on the dimmed backdrop outside `#video-card` closes the overlay only
        // when both `pointerdown` and `click` targeted `#video-overlay` directly (so a drag
        // starting inside `#video-card` and released on the backdrop never closes the clip).
        {
            let weak = Rc::downgrade(shell);
            let overlay_node: JsValue = out.overlay.clone().into();
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                let on_backdrop = ev
                    .target()
                    .is_some_and(|target| JsValue::from(target) == overlay_node);
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.backdrop_down.set(on_backdrop);
                }
            });
            let _ = out
                .overlay
                .add_event_listener_with_callback("pointerdown", closure.as_ref().unchecked_ref());
            closure.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.backdrop_down.set(false);
                }
            });
            let _ = out.overlay.add_event_listener_with_callback(
                "pointercancel",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let overlay_node: JsValue = out.overlay.clone().into();
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    let pressed_on_backdrop = video.backdrop_down.replace(false);
                    if pressed_on_backdrop
                        && ev
                            .target()
                            .is_some_and(|target| JsValue::from(target) == overlay_node)
                    {
                        shell.on_video_close_click();
                    }
                }
            });
            let _ = out
                .overlay
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // Keep `last_pin` aligned with ordinary window resizes so closing a video never
        // mistakes an already-handled resize for a viewport change.
        if let Some(window) = dom::window() {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.last_pin.set(current_viewport_pin());
                }
            });
            let _ =
                window.add_event_listener_with_callback("resize", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // iOS Safari native fullscreen video exit and standard Fullscreen API exit:
        // restore window scroll (0, 0) and visual-viewport pin (outside `draw`), firing
        // `resize` only when the visual viewport's size actually changed.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                dom::reset_page_scroll();
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.sync_viewport_if_changed(true);
                }
            });
            let _ = out.player.add_event_listener_with_callback(
                "webkitendfullscreen",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
        if let Some(document) = dom::document() {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(video) = shell.video() else {
                    return;
                };
                if let Some(fs) = document_fullscreen_element() {
                    if video.overlay.contains(Some(&fs)) {
                        video.in_fullscreen.set(true);
                    }
                } else if video.in_fullscreen.replace(false) {
                    dom::reset_page_scroll();
                    video.sync_viewport_if_changed(true);
                }
            });
            let _ = document.add_event_listener_with_callback(
                "fullscreenchange",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();

            // Keep native Tab traversal (so `<video controls>` buttons remain reachable
            // and fullscreen never traps focus), pulling focus back only when `focusin`
            // lands outside the topmost modal overlay while not in fullscreen. Uses `Fn`
            // (not `FnMut`) because `reclaim_focus()` calls `.focus()`, which dispatches
            // a nested synchronous `focusin` on `document`.
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped()
                    || !shell.video_interactive()
                    || document_fullscreen_element().is_some()
                {
                    return;
                }
                let Some(video) = shell.video() else {
                    return;
                };
                let inside = event
                    .target()
                    .and_then(|target| target.dyn_into::<Node>().ok())
                    .is_some_and(|node| video.overlay.contains(Some(&node)));
                if !inside {
                    video.reclaim_focus();
                }
            });
            let _ = document
                .add_event_listener_with_callback("focusin", closure.as_ref().unchecked_ref());
            closure.forget();
        }
    }
}
