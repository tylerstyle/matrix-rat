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
    AddEventListenerOptions, ClipboardEvent, DragEvent, Element, Event, EventTarget, KeyboardEvent,
    PointerEvent, WheelEvent,
};

use crate::dom;
use crate::files_dom;
use crate::keys::{self, KeyDown};
use crate::pointer;
use crate::shell::{Shell, Work};

/// A press on the grid, while it is held: the pointer, its button and the cell it was
/// last at.
#[derive(Clone, Copy)]
struct Press {
    pointer: i32,
    button: MouseButton,
    cell: (u16, u16),
}

/// The press being dragged; other pointers wait until it ends.
type Held = Cell<Option<Press>>;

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
        move |event| {
            if let Some(event) = event.dyn_ref::<PointerEvent>()
                && pressed(&held, event).is_some()
            {
                held.set(None);
            }
        }
    })?;
    // A right click opens the app's menu, not the browser's (the browser's again once
    // the app is closed).
    on(&term, "contextmenu", {
        let shell = shell.clone();
        move |event| {
            if !shell.stopped() {
                event.prevent_default();
            }
        }
    })?;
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

    // The system's colour scheme, while the app runs: the theme pairing follows it.
    if let Some(query) = dom::light_query() {
        on(&query, "change", {
            let shell = shell.clone();
            move |_| shell.run(Work::Scheme(dom::color_scheme()))
        })?;
    }

    // Hidden file picker (step 16): chosen files are read into `App::on_files`, cancel
    // resets the input and leaves the app as it was.
    let picker: EventTarget = shell.files().picker().clone().into();
    on(&picker, "change", {
        let shell = shell.clone();
        move |_| files_dom::on_picker_change(&shell)
    })?;
    on(&picker, "cancel", {
        let shell = shell.clone();
        move |_| files_dom::on_picker_cancel(&shell)
    })?;

    // Step 16: pasted files and pictures; step 13 handles plain text paste when
    // `paste_files` returns false.
    on(&document, "paste", {
        let shell = shell.clone();
        move |event| {
            let handled = event
                .dyn_ref::<ClipboardEvent>()
                .is_some_and(|event| files_dom::paste_files(&shell, event));
            if !handled {
                // Step 13: plain text paste (`InputEvent::Paste`).
            }
        }
    })?;

    // Step 16: files dropped anywhere on the page go to `App::on_files` instead of
    // navigating away from the app.
    for kind in ["dragenter", "dragover"] {
        on(&document, kind, {
            let shell = shell.clone();
            move |event| {
                if let Some(event) = event.dyn_ref::<DragEvent>() {
                    files_dom::drag_over(&shell, event);
                }
            }
        })?;
    }
    on(&document, "drop", {
        let shell = shell.clone();
        move |event| {
            if let Some(event) = event.dyn_ref::<DragEvent>() {
                files_dom::drop_files(&shell, event);
            }
        }
    })?;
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

/// The press held, if `event` is its pointer's.
fn pressed(held: &Held, event: &PointerEvent) -> Option<Press> {
    held.get()
        .filter(|press| press.pointer == event.pointer_id())
}

fn pointer_down(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    if is_touch(event) || shell.stopped() {
        return;
    }
    // Another pointer is dragging (a pen beside the mouse): this one waits.
    if held
        .get()
        .is_some_and(|press| press.pointer != event.pointer_id())
    {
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
    let pointer = event.pointer_id();
    let _ = term.set_pointer_capture(pointer);
    held.set(Some(Press {
        pointer,
        button,
        cell,
    }));
    shell.run(mouse(MouseEventKind::Down(button), cell, event));
}

fn pointer_move(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    let Some(press) = pressed(held, event) else {
        return;
    };
    let Some(cell) = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
    else {
        return;
    };
    // A drag is told cell by cell, as a terminal reports it.
    if cell == press.cell {
        return;
    }
    held.set(Some(Press { cell, ..press }));
    shell.run(mouse(MouseEventKind::Drag(press.button), cell, event));
}

fn pointer_up(shell: &Rc<Shell>, term: &Element, held: &Held, event: &PointerEvent) {
    let Some(press) = pressed(held, event) else {
        return;
    };
    held.set(None);
    let cell = shell
        .grid(term)
        .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
        .unwrap_or(press.cell);
    shell.run(mouse(MouseEventKind::Up(press.button), cell, event));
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
