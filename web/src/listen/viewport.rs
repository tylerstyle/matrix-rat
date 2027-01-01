//! The part of the page that is in sight, which a phone's keyboard and a zoom make smaller: the app
//! follows it, so that nothing of it lies under the keyboard. The rules, without a browser, are in
//! `crate::viewport`.

use std::cell::Cell;
use std::rc::Rc;

use web_sys::{Event, VisualViewport, Window};

use crate::listener::{NotAdded, on, with};
use crate::shell::Shell;
use crate::{dom, viewport};

/// `window.visualViewport` and the pin last written for it (`--vv-*`), in one place for
/// its listeners ([`install_viewport`]) and for the checks without an event: the shell's
/// beat and the settle checks after the text field's blur (iOS standalone web apps
/// sometimes end a keyboard's dismissal without a last `visualViewport` `resize`).
pub(crate) struct ViewportWatch {
    viewport: VisualViewport,
    pins: Cell<viewport::PinTracker>,
    keyboard: Cell<viewport::KeyboardTracker>,
    kbd_open: Cell<bool>,
    push_back: Cell<viewport::PushBack>,
}

impl ViewportWatch {
    /// Takes `next` as written and says what changed since the pin written last.
    fn update(&self, next: Option<viewport::ViewportPin>) -> viewport::PinChange {
        let mut pins = self.pins.get();
        let change = pins.update(next);
        self.pins.set(pins);
        change
    }

    /// What is known of the phone's keyboard, as of the last look at the viewport, by an event
    /// or without one.
    pub(crate) fn keyboard(&self) -> viewport::KeyboardState {
        self.keyboard.get().state()
    }

    /// A key was pressed that only a real keyboard has
    /// ([`viewport::KeyboardTracker::real_key`]). Returns whether to look at the viewport again.
    pub(crate) fn real_key(&self) -> bool {
        let mut keyboard = self.keyboard.get();
        let news = keyboard.real_key();
        self.keyboard.set(keyboard);
        news
    }

    /// Looks at the visual viewport now: the pin it asks for, and whether the keyboard opened
    /// or closed since the last look.
    fn look(&self) -> (Option<viewport::ViewportPin>, bool) {
        let sample = dom::keyboard_sample(dom::visual_viewport_metrics(&self.viewport));
        let kbd_changed = self.sync_kbd_open(sample);
        (self.keyboard.get().pin(sample), kbd_changed)
    }

    /// Updates `body.mr-kbd-open` only when the soft-keyboard-open boolean changes, and
    /// scrolls the page back where the browser pushed it up for nothing
    /// ([`viewport::KeyboardTracker::pushed_up`]); its `scroll` and `resize` bring the pin.
    fn sync_kbd_open(&self, sample: viewport::KeyboardSample) -> bool {
        let mut keyboard = self.keyboard.get();
        let open = keyboard.update(sample);
        self.keyboard.set(keyboard);
        let mut push_back = self.push_back.get();
        let scroll_back = push_back.take(keyboard.pushed_up(sample));
        self.push_back.set(push_back);
        if scroll_back {
            dom::reset_page_scroll();
        }
        if self.kbd_open.replace(open) == open {
            return false;
        }
        dom::set_kbd_open(open);
        true
    }

    /// Reads the visual viewport and does what its `resize`/`scroll` listener does when
    /// something changed since the pin written last (the pin, and `resize` on `window` for
    /// a new size); while nothing changed, nothing is written.
    pub(crate) fn recheck(&self) -> viewport::PinChange {
        let (next, kbd_changed) = self.look();
        let change = self.update(next);
        match change {
            viewport::PinChange::Unchanged => {
                if kbd_changed {
                    dom::dispatch_resize();
                }
            }
            viewport::PinChange::Moved => {
                dom::apply_viewport_pin(next);
                if kbd_changed {
                    dom::dispatch_resize();
                }
            }
            viewport::PinChange::Resized => {
                dom::apply_viewport_pin(next);
                dom::dispatch_resize();
            }
        }
        change
    }
}

/// Tracks `window.visualViewport` so `body` (and therefore `#term` and `#field`)
/// follows mobile soft keyboards while keeping full layout size during pinch-zoom
/// (docs/developers/WEB-PHASE-2.md §3). Gives the [`ViewportWatch`] its listeners share, for the
/// checks without an event; `None` in a browser without a visual viewport.
///
/// Installed BEFORE `DomBackend::new_by_id("term")` so:
/// 1. the initial `--vv-*` CSS custom properties are in place before ratzilla's first
///    measurement;
/// 2. our `window` `resize` sync runs BEFORE ratzilla's own `resize` listener, so
///    ratzilla measures `#term` at the updated viewport size in one pass;
/// 3. `visualViewport` `resize`/`scroll` events that change width, height, or zoom state
///    without a browser `window` `resize` (iOS soft keyboard) dispatch `resize` on
///    `window` so ratzilla re-measures `#term`.
pub(crate) fn install_viewport() -> Result<Option<Rc<ViewportWatch>>, &'static str> {
    let window = dom::window().ok_or("no window")?;
    let Some(viewport) = window.visual_viewport() else {
        return Ok(None);
    };
    let sample = dom::keyboard_sample(dom::visual_viewport_metrics(&viewport));
    let mut keyboard = viewport::KeyboardTracker::new(dom::is_ios());
    let initial_kbd = keyboard.update(sample);
    let initial = keyboard.pin(sample);
    dom::apply_viewport_pin(initial);
    if initial_kbd {
        dom::set_kbd_open(true);
    }
    let watch = Rc::new(ViewportWatch {
        viewport: viewport.clone(),
        pins: Cell::new(viewport::PinTracker::new(initial)),
        keyboard: Cell::new(keyboard),
        kbd_open: Cell::new(initial_kbd),
        push_back: Cell::new(viewport::PushBack::default()),
    });

    on(&window, "resize", {
        let watch = watch.clone();
        move |_| {
            let (next, _) = watch.look();
            if watch.update(next) != viewport::PinChange::Unchanged {
                dom::apply_viewport_pin(next);
            }
        }
    })?;

    for kind in ["resize", "scroll"] {
        on(&viewport, kind, {
            let watch = watch.clone();
            move |_| {
                let _ = watch.recheck();
            }
        })?;
    }
    Ok(Some(watch))
}

/// The rest of what follows the window's size, once there is a grid. ratzilla measures the grid
/// again on a window `resize` (its own listener, added before this one) and builds it in its next
/// draw.
pub(super) fn install(shell: &Rc<Shell>, window: &Window) -> Result<(), NotAdded> {
    on(
        window,
        "resize",
        with(shell, |shell, _: &Event| {
            shell.refresh_cached_grid();
            shell.sync_overlay_rect();
            shell.ask_frame();
        }),
    )?;
    if let Some(viewport) = window.visual_viewport() {
        for kind in ["resize", "scroll"] {
            on(
                &viewport,
                kind,
                with(shell, |shell, _: &Event| {
                    shell.refresh_cached_grid();
                    shell.sync_overlay_rect();
                }),
            )?;
        }
    }
    Ok(())
}
