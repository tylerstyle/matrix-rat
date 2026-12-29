//! Mouse, pen and fingers on the grid: clicks, drags, the wheel, taps, long presses, swipes and two
//! fingers that make the text larger. One of them at a time: while one is down, the others wait. How
//! a finger's way becomes a gesture is in `crate::pointer`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use matrix_rat_engine::engine::{
    BarKey, InputEvent, Instant, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    ShellCommand, sleep_until,
};
use web_sys::{Element, PointerEvent, WheelEvent};

use crate::dom;
use crate::field::GestureFocus;
use crate::pointer::{self, PinchStart, PinchZoom, TouchEffect, TouchGesture, WheelScroll};
use crate::shell::{Shell, Work};

/// A mouse press on the grid, while it is held: the pointer, its button, the cell it
/// was last at, and whether a drag moved it to another cell.
#[derive(Clone, Copy)]
pub(super) struct Press {
    pub(super) pointer: i32,
    pub(super) button: MouseButton,
    pub(super) cell: (u16, u16),
    pub(super) moved: bool,
}

/// A mouse press held on `Ctrl` or `Alt` on the key bar: short release taps `Off <-> Latched`
/// (or releases `Locked`); holding >= `KEYBAR_LONG_PRESS_MS` locks the modifier across keys.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BarHold {
    pub(super) pointer: i32,
    key: BarKey,
    generation: u64,
}

/// The press being dragged; other pointers (and touch) wait until it ends.
pub(super) type Held = Cell<Option<Press>>;

/// The active mouse press on `Ctrl`/`Alt` on the key bar.
pub(super) type KeyBarHold = Cell<Option<BarHold>>;

/// The active touch gesture; other pointers (and mouse) wait until it ends.
pub(super) type Touch = RefCell<TouchGesture>;

/// Two-pointer / iOS Safari pinch-to-resize state over `#term`.
pub(super) type Pinch = RefCell<PinchZoom>;

/// A mouse event for the app at a cell.
fn mouse(kind: MouseEventKind, (column, row): (u16, u16), event: &web_sys::MouseEvent) -> Work {
    Work::Input(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: pointer::modifiers(event.shift_key(), event.ctrl_key(), event.alt_key()),
    }))
}

/// A touch-synthesized mouse event (no keyboard modifiers).
fn touch_mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> Work {
    Work::Input(InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
}

/// Delivers the engine input events produced by a touch gesture.
fn emit_touch(shell: &Rc<Shell>, effect: TouchEffect, time_ms: f64) {
    match effect {
        TouchEffect::Tap { cell } => {
            if let Some(key) = shell.key_bar_hit(cell.0, cell.1) {
                shell.press_bar_key(key);
                return;
            }
            if shell.is_composer_send_hit(cell.0, cell.1) {
                shell.press_composer_send();
                return;
            }
            let gesture = if shell.is_paste_text_hit(cell.0, cell.1) {
                GestureFocus::Preserve
            } else {
                GestureFocus::GridTap {
                    tapped_text_hit: shell.is_text_hit(cell.0, cell.1),
                }
            };
            shell.run_gesture(
                touch_mouse(MouseEventKind::Down(MouseButton::Left), cell),
                gesture,
            );
            shell.run(touch_mouse(MouseEventKind::Up(MouseButton::Left), cell));
        }
        TouchEffect::LongPress { cell } => {
            if let Some(key) = shell.key_bar_hit(cell.0, cell.1) {
                if matches!(key, BarKey::Ctrl | BarKey::Alt) {
                    shell.long_press_bar_key(key);
                }
                return;
            }
            if shell.is_composer_send_hit(cell.0, cell.1) {
                return;
            }
            shell.run(touch_mouse(MouseEventKind::Down(MouseButton::Right), cell));
            shell.run(touch_mouse(MouseEventKind::Up(MouseButton::Right), cell));
        }
        TouchEffect::Swipe { lines, cell } => {
            shell.run(Work::Input(InputEvent::Scroll {
                column: cell.0,
                row: cell.1,
                lines,
            }));
        }
        TouchEffect::GlideStart {
            velocity_px_per_ms,
            cell,
        } => {
            shell.start_glide(velocity_px_per_ms, cell, time_ms);
        }
    }
}

pub(super) fn is_touch(event: &PointerEvent) -> bool {
    event.pointer_type() == "touch"
}

/// Refreshes `#term`'s hover cursor class for a non-touch pointer event's cell.
pub(super) fn refresh_hover_cursor(shell: &Shell, event: &PointerEvent) {
    if shell.stopped() {
        return;
    }
    if shell.emoji_interactive() || shell.video_interactive() {
        shell.reset_hover_cursor();
    } else if let Some(cell) = shell
        .cached_grid()
        .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
    {
        shell.update_hover_cursor(cell.0, cell.1);
    } else {
        shell.reset_hover_cursor();
    }
}

/// The press held, if `event` is its pointer's.
pub(super) fn pressed(held: &Held, event: &PointerEvent) -> Option<Press> {
    held.get()
        .filter(|press| press.pointer == event.pointer_id())
}

fn spawn_long_press(
    shell: &Rc<Shell>,
    touch: &Rc<Touch>,
    pointer: i32,
    generation: u64,
    start_cell: Option<(u16, u16)>,
) {
    let shell_weak = Rc::downgrade(shell);
    let touch_ref = touch.clone();
    let delay_ms = if start_cell.is_some_and(|c| {
        matches!(
            shell.key_bar_hit(c.0, c.1),
            Some(BarKey::Ctrl | BarKey::Alt)
        )
    }) {
        pointer::KEYBAR_LONG_PRESS_MS
    } else {
        pointer::LONG_PRESS_MS
    };
    let deadline = Instant::now() + Duration::from_millis(delay_ms);
    wasm_bindgen_futures::spawn_local(async move {
        sleep_until(deadline).await;
        let Some(shell) = shell_weak.upgrade() else {
            return;
        };
        if shell.stopped() {
            return;
        }
        let effect = touch_ref.borrow_mut().long_press(pointer, generation);
        if let Some(effect) = effect {
            emit_touch(&shell, effect, 0.0);
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "DOM pointer state cells shared across term listeners"
)]
pub(super) fn pointer_down(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &Rc<KeyBarHold>,
    bar_hold_gen: &Cell<u64>,
    touch: &Rc<Touch>,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    shell.field().commit_composition();
    shell.observe_pointer_type(&event.pointer_type());
    if is_touch(event) {
        shell.reset_hover_cursor();
        // One pointer at a time: ignore touch while a mouse drag or bar hold is active.
        if held.get().is_some() || bar_hold.get().is_some() {
            return;
        }
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        let pointer = event.pointer_id();
        if event.is_primary() {
            pinch.borrow_mut().reset_for_primary(pointer);
            shell.viewer_reset_for_primary(pointer);
            touch.borrow_mut().reset_for_primary(pointer);
        }
        if dom::is_page_zoomed() {
            pinch.borrow_mut().clear();
            if !event.is_primary() || touch.borrow().is_active() {
                touch.borrow_mut().clear();
                return;
            }
            let Some(grid) = shell.grid(term) else {
                return;
            };
            let start_cell = grid.cell_at(x, y);
            let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
                return;
            };
            spawn_long_press(shell, touch, pointer, generation, start_cell);
            return;
        }
        if shell.viewer_interactive() {
            pinch.borrow_mut().clear();
            let pinch_start = shell.viewer_pointer_down(pointer, x, y);
            if pinch_start == PinchStart::Started {
                touch.borrow_mut().clear();
                event.prevent_default();
                let _ = term.set_pointer_capture(pointer);
                return;
            }
            if shell.viewer_blocks_single_touch() {
                event.prevent_default();
                return;
            }
            let Some(grid) = shell.grid(term) else {
                return;
            };
            let start_cell = grid.cell_at(x, y);
            let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
                return;
            };
            event.prevent_default();
            let _ = term.set_pointer_capture(pointer);
            spawn_long_press(shell, touch, pointer, generation, start_cell);
            return;
        }
        let pinch_start = pinch.borrow_mut().down(pointer, x, y, false);
        if pinch_start == PinchStart::Started {
            touch.borrow_mut().clear();
            event.prevent_default();
            let _ = term.set_pointer_capture(pointer);
            return;
        }
        if pinch.borrow().blocks_single_touch() {
            event.prevent_default();
            return;
        }
        let Some(grid) = shell.grid(term) else {
            return;
        };
        let start_cell = grid.cell_at(x, y);
        let Some(generation) = touch.borrow_mut().down(pointer, x, y, time_ms, &grid) else {
            return;
        };
        event.prevent_default();
        let _ = term.set_pointer_capture(pointer);
        spawn_long_press(shell, touch, pointer, generation, start_cell);
        return;
    }

    // Another pointer is dragging (touch, pinch, or another mouse/pen): this one waits.
    if touch.borrow().is_active()
        || pinch.borrow().blocks_single_touch()
        || shell.viewer_blocks_single_touch()
        || bar_hold
            .get()
            .is_some_and(|h| h.pointer != event.pointer_id())
        || held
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
    if button == MouseButton::Left
        && let Some(key) = shell.key_bar_hit(cell.0, cell.1)
    {
        event.prevent_default();
        if matches!(key, BarKey::Ctrl | BarKey::Alt) {
            let pointer = event.pointer_id();
            let _ = term.set_pointer_capture(pointer);
            let generation = bar_hold_gen.get().wrapping_add(1);
            bar_hold_gen.set(generation);
            let hold = BarHold {
                pointer,
                key,
                generation,
            };
            bar_hold.set(Some(hold));
            let shell_weak = Rc::downgrade(shell);
            let bar_hold_ref = bar_hold.clone();
            let deadline = Instant::now() + Duration::from_millis(pointer::KEYBAR_LONG_PRESS_MS);
            wasm_bindgen_futures::spawn_local(async move {
                sleep_until(deadline).await;
                let Some(shell) = shell_weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                if bar_hold_ref.get() == Some(hold) {
                    bar_hold_ref.set(None);
                    shell.long_press_bar_key(key);
                }
            });
        } else {
            shell.press_bar_key(key);
        }
        return;
    }
    if button == MouseButton::Left && shell.is_composer_send_hit(cell.0, cell.1) {
        event.prevent_default();
        shell.press_composer_send();
        return;
    }
    // No selection of the grid's text, no focus moved; the drag stays ours when the
    // pointer leaves the grid.
    event.prevent_default();
    let pointer = event.pointer_id();
    let _ = term.set_pointer_capture(pointer);
    held.set(Some(Press {
        pointer,
        button,
        cell,
        moved: false,
    }));
    shell.set_pointer_held(true);
    let gesture = if button == MouseButton::Left {
        if shell.is_paste_text_hit(cell.0, cell.1) {
            GestureFocus::Preserve
        } else {
            GestureFocus::GridTap {
                tapped_text_hit: shell.is_text_hit(cell.0, cell.1),
            }
        }
    } else {
        GestureFocus::None
    };
    shell.run_gesture(mouse(MouseEventKind::Down(button), cell, event), gesture);
}

pub(super) fn pointer_move(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &KeyBarHold,
    touch: &Touch,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if shell.stopped() {
        return;
    }
    if is_touch(event) {
        let pointer = event.pointer_id();
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        let page_zoomed = dom::is_page_zoomed();
        if !page_zoomed && shell.viewer_interactive() {
            pinch.borrow_mut().clear();
            let (cancel_touch, blocked) = shell.viewer_pointer_move(pointer, x, y);
            if cancel_touch {
                touch.borrow_mut().clear();
            }
            if blocked {
                return;
            }
        } else {
            let (delta, blocked) = {
                let mut p = pinch.borrow_mut();
                (
                    p.move_to(pointer, x, y, page_zoomed || shell.viewer_interactive()),
                    p.blocks_single_touch(),
                )
            };
            if delta != 0 {
                shell.run(Work::StepTextSize(delta));
            }
            if blocked {
                return;
            }
        }
        let Some(grid) = shell.grid(term) else {
            return;
        };
        let effect = touch.borrow_mut().move_to(pointer, x, y, time_ms, &grid);
        if let Some(effect) = effect {
            emit_touch(shell, effect, time_ms);
        }
        return;
    }
    if let Some(hold) = bar_hold.get().filter(|h| h.pointer == event.pointer_id()) {
        let on_key = shell
            .grid(term)
            .and_then(|grid| grid.cell_at(event.client_x().into(), event.client_y().into()))
            .and_then(|cell| shell.key_bar_hit(cell.0, cell.1))
            == Some(hold.key);
        if !on_key {
            bar_hold.set(None);
        }
        return;
    }
    if !is_touch(event) && held.get().is_none() {
        refresh_hover_cursor(shell, event);
    }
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
    held.set(Some(Press {
        cell,
        moved: true,
        ..press
    }));
    shell.run(mouse(MouseEventKind::Drag(press.button), cell, event));
}

pub(super) fn pointer_up(
    shell: &Rc<Shell>,
    term: &Element,
    held: &Held,
    bar_hold: &KeyBarHold,
    touch: &Touch,
    pinch: &Pinch,
    event: &PointerEvent,
) {
    if is_touch(event) {
        let pointer = event.pointer_id();
        let x = f64::from(event.client_x());
        let y = f64::from(event.client_y());
        let time_ms = event.time_stamp();
        pinch.borrow_mut().up(pointer);
        let viewer_up = shell.viewer_pointer_up(pointer, x, y);
        let effect = if viewer_up.suppress_tap {
            touch.borrow_mut().cancel(pointer);
            None
        } else {
            touch.borrow_mut().up(pointer, time_ms)
        };
        if !shell.stopped() {
            if let Some(swipe) = viewer_up.swipe {
                let older = matches!(swipe, pointer::ViewerSwipe::Older);
                shell.run(Work::Input(InputEvent::Shell(ShellCommand::ViewerStep(
                    older,
                ))));
            } else if let Some(effect) = effect {
                emit_touch(shell, effect, time_ms);
            }
        }
        return;
    }
    if let Some(hold) = bar_hold.get().filter(|h| h.pointer == event.pointer_id()) {
        bar_hold.set(None);
        if !shell.stopped() {
            shell.press_bar_key(hold.key);
        }
        return;
    }
    let Some(press) = pressed(held, event) else {
        return;
    };
    held.set(None);
    shell.set_pointer_held(false);
    if shell.stopped() {
        return;
    }
    let cell = if press.moved {
        shell
            .grid(term)
            .and_then(|grid| grid.cell_near(event.client_x().into(), event.client_y().into()))
            .unwrap_or(press.cell)
    } else {
        press.cell
    };
    shell.run(mouse(MouseEventKind::Up(press.button), cell, event));
    refresh_hover_cursor(shell, event);
}

/// Wheel over the grid: pixel, line and page modes brought to signed whole lines. With
/// Ctrl it is the browser's zoom. Horizontal-only wheel events still prevent default so
/// sideways trackpad swipes cannot trigger browser back/forward navigation.
pub(super) fn wheel(
    shell: &Rc<Shell>,
    term: &Element,
    scroll: &Cell<WheelScroll>,
    event: &WheelEvent,
) {
    if event.ctrl_key() || shell.stopped() {
        return;
    }
    let delta_y = event.delta_y();
    let delta_x = event.delta_x();
    let has_y = delta_y.is_finite() && delta_y != 0.0;
    let has_x = delta_x.is_finite() && delta_x != 0.0;
    if !has_y && !has_x {
        return;
    }
    event.prevent_default();
    if !has_y {
        return;
    }
    shell.cancel_glide();
    let Some(grid) = shell.grid(term) else {
        return;
    };
    let Some(cell) = grid.cell_near(event.client_x().into(), event.client_y().into()) else {
        return;
    };
    let pane_key = shell.scroll_pane_key(cell.0, cell.1);
    let mut state = scroll.get();
    let result = state.feed(
        delta_y,
        event.delta_mode(),
        event.time_stamp(),
        pane_key,
        &grid,
    );
    scroll.set(state);
    if let Some(lines) = result {
        shell.run(Work::Input(InputEvent::Scroll {
            column: cell.0,
            row: cell.1,
            lines,
        }));
    }
}
