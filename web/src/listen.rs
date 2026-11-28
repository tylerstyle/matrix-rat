//! The page's listeners: our own, never ratzilla's (its listeners sit on the grid, which
//! it replaces on a resize, ratzilla #192; and it has only `keydown` and the mouse).
//! Keys on the document, the pointer and the wheel on `#term`, which stays when ratzilla
//! rebuilds the grid inside it; the window's size and focus; the colour scheme
//! (docs/WEB-PHASE-2.md §2).

use std::cell::Cell;
use std::rc::Rc;

use matrix_rat_engine::engine::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    AddEventListenerOptions, BeforeUnloadEvent, Element, Event, EventTarget, KeyboardEvent,
    PageTransitionEvent, PointerEvent, WheelEvent,
};

use crate::dom;
use crate::keys::{self, KeyDown};
use crate::pointer;
use crate::shell::{Shell, Work};

/// The button pressed on the grid and the cell it was last at, while it is held.
type Held = Cell<Option<(MouseButton, (u16, u16))>>;

/// Adds `handler` as the listener of `kind` on `target`, for the page's whole life.
fn on(
    target: &EventTarget,
    kind: &str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), &'static str> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    target
        .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
        .map_err(|_| "a listener could not be added")?;
    closure.forget();
    Ok(())
}

/// As [`on`], for a listener that may call `preventDefault` on an event the browser
/// would otherwise take as passive (the wheel).
fn on_active(
    target: &EventTarget,
    kind: &str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), &'static str> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    let options = AddEventListenerOptions::new();
    options.set_passive(false);
    target
        .add_event_listener_with_callback_and_add_event_listener_options(
            kind,
            closure.as_ref().unchecked_ref(),
            &options,
        )
        .map_err(|_| "a listener could not be added")?;
    closure.forget();
    Ok(())
}

pub(crate) fn install(shell: &Rc<Shell>) -> Result<(), &'static str> {
    let window = dom::window().ok_or("no window")?;
    let document = dom::document().ok_or("no document")?;
    let term = dom::element("term").ok_or("no #term")?;

    on(&document, "keydown", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<KeyboardEvent>() {
                keydown(&shell, event);
            }
        }
    })?;

    let held: Rc<Held> = Rc::new(Cell::new(None));
    on(&term, "pointerdown", {
        let (shell, term, held) = (shell.clone(), term.clone(), held.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_down(&shell, &term, &held, event);
            }
        }
    })?;
    on(&term, "pointermove", {
        let (shell, term, held) = (shell.clone(), term.clone(), held.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_move(&shell, &term, &held, event);
            }
        }
    })?;
    on(&term, "pointerup", {
        let (shell, term, held) = (shell.clone(), term.clone(), held.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>() {
                pointer_up(&shell, &term, &held, event);
            }
        }
    })?;
    on(&term, "pointercancel", {
        let held = held.clone();
        move |_| held.set(None)
    })?;
    // A right click opens the app's menu, not the browser's.
    on(&term, "contextmenu", |event| event.prevent_default())?;
    on_active(&term, "wheel", {
        let (shell, term) = (shell.clone(), term.clone());
        move |event| {
            if let Some(event) = event.dyn_ref::<WheelEvent>() {
                wheel(&shell, &term, event);
            }
        }
    })?;

    // ratzilla measures the grid again on a window resize (its own listener, added
    // before this one) and builds it in its next draw.
    on(&window, "resize", {
        let shell = shell.clone();
        move |_| shell.ask_frame()
    })?;

    // The window's focus, for the engine's notices and read receipts.
    on(&window, "focus", {
        let shell = shell.clone();
        move |_| shell.run(Work::Input(InputEvent::FocusGained))
    })?;
    on(&window, "blur", {
        let shell = shell.clone();
        move |_| shell.run(Work::Input(InputEvent::FocusLost))
    })?;
    on(&document, "visibilitychange", {
        let (shell, document) = (shell.clone(), document.clone());
        move |_| {
            if document.hidden() {
                shell.run(Work::Input(InputEvent::FocusLost));
            } else if document.has_focus().unwrap_or(false) {
                shell.run(Work::Input(InputEvent::FocusGained));
            }
        }
    })?;

    // Leaving the page while a send is on its way loses it: the browser asks first.
    on(&window, "beforeunload", {
        let shell = shell.clone();
        move |event| {
            if shell.sends_out()
                && let Some(event) = event.dyn_ref::<BeforeUnloadEvent>()
            {
                event.prevent_default();
                // Older browsers ask only with a return value set.
                event.set_return_value("");
            }
        }
    })?;
    // The page shown again from the back-forward cache (Back from the account
    // service): a login by the browser under way did not come back.
    on(&window, "pageshow", {
        let shell = shell.clone();
        move |event| {
            if event
                .dyn_ref::<PageTransitionEvent>()
                .is_some_and(PageTransitionEvent::persisted)
            {
                shell.run(Work::PageShown);
            }
        }
    })?;

    // The system's colour scheme, while the app runs: the theme pairing follows it.
    if let Some(query) = dom::light_query() {
        on(&query, "change", {
            let shell = shell.clone();
            move |_| shell.run(Work::Scheme(dom::color_scheme()))
        })?;
    }
    Ok(())
}

/// A key: to the app, and the browser's own action stopped; or the browser's.
fn keydown(shell: &Rc<Shell>, event: &KeyboardEvent) {
    // Once the app is closed or stopped, every key is the browser's again.
    if shell.stopped() {
        return;
    }
    // Step 15: keys in the text field are the field's, except those that mean more than
    // editing.
    let (key, code) = (event.key(), event.code());
    let down = KeyDown {
        key: &key,
        code: &code,
        ctrl: event.ctrl_key(),
        alt: event.alt_key(),
        shift: event.shift_key(),
        meta: event.meta_key(),
        alt_graph: event.get_modifier_state("AltGraph"),
        composing: event.is_composing(),
        key_code: event.key_code(),
        repeat: event.repeat(),
    };
    let Some(key) = keys::key_event(&down) else {
        return;
    };
    event.prevent_default();
    shell.run(Work::Input(InputEvent::Key(key)));
}

/// A mouse event for the app at a cell.
fn mouse(kind: MouseEventKind, (column, row): (u16, u16), event: &web_sys::MouseEvent) -> Work {
    Work::Input(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: pointer::modifiers(event.shift_key(), event.ctrl_key(), event.alt_key()),
    }))
}

/// Touch is step 13's: a tap, a long press, a swipe.
fn is_touch(event: &PointerEvent) -> bool {
    event.pointer_type() == "touch"
}

fn pointer_down(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    if is_touch(event) || shell.stopped() {
        return;
    }
    let Some(button) = pointer::button(event.button()) else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    // No selection of the grid's text, no focus moved; the drag stays ours when the
    // pointer leaves the grid.
    event.prevent_default();
    let _ = term.set_pointer_capture(event.pointer_id());
    held.set(Some((button, cell)));
    shell.run(mouse(MouseEventKind::Down(button), cell, event));
}

fn pointer_move(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    let Some((button, last)) = held.get() else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    // A drag is told cell by cell, as a terminal reports it.
    if cell == last {
        return;
    }
    held.set(Some((button, cell)));
    shell.run(mouse(MouseEventKind::Drag(button), cell, event));
}

fn pointer_up(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    let Some((button, last)) = held.take() else {
        return;
    };
    let cell = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
        .unwrap_or(last);
    shell.run(mouse(MouseEventKind::Up(button), cell, event));
}

/// One step of the wheel over the grid. With Ctrl it is the browser's zoom.
fn wheel(shell: &Rc<Shell>, term: &Element, event: &WheelEvent) {
    if event.ctrl_key() || shell.stopped() {
        return;
    }
    event.prevent_default();
    let Some(kind) = pointer::wheel(event.delta_y()) else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    shell.run(mouse(kind, cell, event));
}
