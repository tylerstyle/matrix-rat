//! Mouse, pen and fingers on the grid: clicks, drags, the wheel, taps, long presses, swipes and two
//! fingers that make the text larger. One of them at a time: while one is down, the others wait. How
//! a finger's way becomes a gesture is in `crate::pointer`, and what a key of the key bar does that
//! is held in `crate::bar_hold`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use matrix_rat_engine::engine::{
    BarKey, InputEvent, Instant, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    ShellCommand, Touched, sleep_until,
};
use web_sys::{Document, Element, Event, PointerEvent, WheelEvent, Window};

use super::fingers;
use crate::bar_hold::{self, BarHold, HeldBy, WhenHeld};
use crate::dom;
use crate::field::GestureFocus;
use crate::listener::{NotAdded, on, on_active, with};
use crate::pointer::{
    self, PinchStart, PinchZoom, TouchEffect, TouchFor, TouchGesture, WheelScroll,
};
use crate::shell::{Shell, Work};

/// A mouse press on the grid, while it is held: the pointer, its button, the cell it
/// was last at, and whether a drag moved it to another cell.
#[derive(Clone, Copy)]
struct Press {
    pointer: i32,
    button: MouseButton,
    cell: (u16, u16),
    moved: bool,
}

/// A mouse press on a key of the key bar that it may hold. An arrow has made its first step, and
/// goes on ([`BarHold`]). `Ctrl` and `Alt` wait: short release taps `Off <-> Latched` (or releases
/// `Locked`); holding >= `KEYBAR_LONG_PRESS_MS` locks the modifier across keys.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BarPress {
    pointer: i32,
    key: BarKey,
    generation: u64,
}

/// What is held down over the grid, for all the listeners that are told of it. The listeners keep
/// it for the page's whole life.
pub(super) struct Pointers {
    pub(super) shell: Rc<Shell>,
    term: Element,
    /// The press being dragged; other pointers (and touch) wait until it ends.
    held: Cell<Option<Press>>,
    /// The active mouse press on `Ctrl`, `Alt` or an arrow of the key bar.
    bar_press: Cell<Option<BarPress>>,
    bar_press_gen: Cell<u64>,
    /// The active touch gesture; other pointers (and mouse) wait until it ends.
    pub(super) touch: RefCell<TouchGesture>,
    /// What the finger of that gesture came down on, if that is known: something else may be there
    /// as it leaves.
    touched: RefCell<Option<Touched>>,
    /// Two-pointer / iOS Safari pinch-to-resize state over `#term`.
    pub(super) pinch: RefCell<PinchZoom>,
    wheel: Cell<WheelScroll>,
}

pub(super) fn install(
    shell: &Rc<Shell>,
    window: &Window,
    document: &Document,
    term: &Element,
) -> Result<Rc<Pointers>, NotAdded> {
    let pointers = &Rc::new(Pointers {
        shell: shell.clone(),
        term: term.clone(),
        held: Cell::new(None),
        bar_press: Cell::new(None),
        bar_press_gen: Cell::new(0),
        touch: RefCell::new(TouchGesture::default()),
        touched: RefCell::new(None),
        pinch: RefCell::new(PinchZoom::default()),
        wheel: Cell::new(WheelScroll::default()),
    });
    on(term, "pointerdown", with(pointers, Pointers::down))?;
    on(term, "pointermove", with(pointers, Pointers::moved))?;
    on(term, "pointerup", with(pointers, Pointers::up))?;
    on(term, "pointercancel", with(pointers, Pointers::cancel))?;
    on(
        term,
        "pointerleave",
        with(shell, |shell, _: &Event| {
            if !shell.stopped() {
                shell.reset_hover_cursor();
            }
        }),
    )?;
    // Nothing is to happen on this one: it is there for Chrome, which moves a touch by up to some
    // 15 px onto the nearest thing that it takes for one to tap: a text field, a button, or what
    // listens for the mouse. The grid listens for pointers only, which does not count, and so a
    // finger on the cross of an attached file came down in the text field right below it. With this
    // the grid counts as well, and a touch on it stays where the finger is.
    // iPhones and iPads move no touch, but they may make a mouse click of a finger that rests on
    // what listens for the mouse, and a click on the grid takes the focus from the text field, and
    // the keyboard goes with it. They do without.
    if !dom::is_ios() {
        on(term, "mousedown", |_| {})?;
    }
    // Window fallback for touch pointerup/pointercancel: catches pointers whose target
    // <span> was replaced mid-gesture by ratzilla's resize rebuild or that lifted outside #term.
    for kind in ["pointerup", "pointercancel"] {
        on(
            window,
            kind,
            with(pointers, |pointers, event: &PointerEvent| {
                if is_touch(event) {
                    pointers.cancel_finger(event.pointer_id());
                }
            }),
        )?;
    }
    fingers::install(pointers, window, document, term)?;
    // If capture is lost without a normal up/cancel, drop the gesture so other pointers
    // are never locked out and no stale long press fires.
    on(term, "lostpointercapture", with(pointers, Pointers::cancel))?;
    on(term, "contextmenu", with(shell, no_browser_menu))?;
    on_active(term, "wheel", with(pointers, Pointers::wheel))?;
    Ok(pointers.clone())
}

/// A right click or long press opens the app's menu, not the browser's (the browser's
/// again once the app is closed).
pub(super) fn no_browser_menu(shell: &Rc<Shell>, event: &Event) {
    if !shell.stopped() {
        event.prevent_default();
    }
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

/// The click that a touch at `cell` becomes: the button goes down, for what the finger came down
/// on, and up again. (No keyboard modifiers.)
fn touch_click(button: MouseButton, cell: (u16, u16), touched: Option<Touched>) -> [Work; 2] {
    let mouse = |kind| MouseEvent {
        kind,
        column: cell.0,
        row: cell.1,
        modifiers: KeyModifiers::NONE,
    };
    [
        Work::Touch(mouse(MouseEventKind::Down(button)), touched),
        Work::Input(InputEvent::Mouse(mouse(MouseEventKind::Up(button)))),
    ]
}

/// What a tap at `cell`, by a finger that came down on `touched`, does with the focus of the page's
/// text field. (A tap on a room or a message is none on the field that may be at its place by now.)
fn tap_focus(shell: &Shell, cell: (u16, u16), touched: Option<&Touched>) -> GestureFocus {
    if touched.is_some_and(Touched::is_followed) {
        GestureFocus::GridTap {
            tapped_text_hit: false,
        }
    } else {
        click_focus(shell, cell)
    }
}

/// What a click at `cell` does with the focus of the page's text field.
fn click_focus(shell: &Shell, cell: (u16, u16)) -> GestureFocus {
    if shell.is_paste_text_hit(cell.0, cell.1) {
        GestureFocus::Preserve
    } else {
        GestureFocus::GridTap {
            tapped_text_hit: shell.is_text_hit(cell.0, cell.1),
        }
    }
}

/// Whose a touch is that began on `touched` and ends at `cell`.
fn touch_for(shell: &Shell, cell: (u16, u16), touched: Option<&Touched>) -> TouchFor {
    let key = shell.key_bar_hit(cell.0, cell.1);
    let send = shell.is_composer_send_hit(cell.0, cell.1);
    TouchFor::new(touched, key, send)
}

pub(super) fn is_touch(event: &PointerEvent) -> bool {
    event.pointer_type() == "touch"
}

/// Where on the page it is, in CSS pixels. The browser says it to a fraction of one, which web-sys
/// leaves out: a finger in the topmost part of a row would count for the row above.
fn position(event: &web_sys::MouseEvent) -> (f64, f64) {
    let exact = |name| fingers::number(event, name).filter(|at| at.is_finite());
    (
        exact("clientX").unwrap_or_else(|| event.client_x().into()),
        exact("clientY").unwrap_or_else(|| event.client_y().into()),
    )
}

/// Refreshes `#term`'s hover cursor class for a non-touch pointer event's cell.
fn refresh_hover_cursor(shell: &Shell, event: &PointerEvent) {
    if shell.stopped() {
        return;
    }
    let (x, y) = position(event);
    if shell.emoji_interactive() || shell.video_interactive() {
        shell.reset_hover_cursor();
    } else if let Some(cell) = shell.cached_grid().and_then(|grid| grid.cell_at(x, y)) {
        shell.update_hover_cursor(cell.0, cell.1);
    } else {
        shell.reset_hover_cursor();
    }
}

impl Pointers {
    /// The press held, if `event` is its pointer's.
    fn pressed(&self, event: &PointerEvent) -> Option<Press> {
        self.held
            .get()
            .filter(|press| press.pointer == event.pointer_id())
    }

    /// The press on the key bar, if `event` is its pointer's.
    fn bar_pressed(&self, event: &PointerEvent) -> Option<BarPress> {
        self.bar_press
            .get()
            .filter(|press| press.pointer == event.pointer_id())
    }

    /// The cell under the pointer, `None` beside the grid.
    fn cell_at(&self, event: &PointerEvent) -> Option<(u16, u16)> {
        let (x, y) = position(event);
        self.shell.grid(&self.term)?.cell_at(x, y)
    }

    /// The cell under the pointer, or the nearest one beside the grid.
    fn cell_near(&self, event: &PointerEvent) -> Option<(u16, u16)> {
        let (x, y) = position(event);
        self.shell.grid(&self.term)?.cell_near(x, y)
    }

    /// The pointer is ours until it is let go, also when it leaves the grid, and the browser does
    /// nothing of its own with it.
    fn keep(&self, event: &PointerEvent) {
        event.prevent_default();
        let _ = self.term.set_pointer_capture(event.pointer_id());
    }

    /// A finger that is gone, or that the browser took for itself.
    fn cancel_finger(&self, pointer: i32) {
        self.pinch.borrow_mut().up(pointer);
        self.shell.viewer_pointer_cancel(pointer);
        let mut touch = self.touch.borrow_mut();
        touch.cancel(pointer);
        if !touch.is_active() {
            self.touched.take();
        }
    }

    /// The pointer is gone and does not say where it was let go: what it had begun is off.
    fn cancel(self: &Rc<Self>, event: &PointerEvent) {
        if is_touch(event) {
            self.cancel_finger(event.pointer_id());
            return;
        }
        if self.bar_pressed(event).is_some() {
            self.bar_press.set(None);
        }
        if self.pressed(event).is_some() {
            self.held.set(None);
            self.shell.set_pointer_held(false);
            refresh_hover_cursor(&self.shell, event);
        }
    }

    /// Lets everything go: once the window has lost the focus or is hidden, the browser does not say
    /// any more when a button comes up or a finger leaves.
    pub(super) fn release_all(&self) {
        self.shell.cancel_glide();
        self.held.set(None);
        self.shell.set_pointer_held(false);
        self.bar_press.set(None);
        self.touch.borrow_mut().clear();
        self.touched.take();
        self.pinch.borrow_mut().clear();
        self.shell.viewer_clear_gesture();
    }

    /// A finger that stays where it is becomes a long press.
    fn spawn_long_press(
        self: &Rc<Self>,
        pointer: i32,
        generation: u64,
        start_cell: Option<(u16, u16)>,
    ) {
        let delay_ms = if start_cell.is_some_and(|c| {
            matches!(
                self.shell.key_bar_hit(c.0, c.1),
                Some(BarKey::Ctrl | BarKey::Alt)
            )
        }) {
            pointer::KEYBAR_LONG_PRESS_MS
        } else {
            pointer::LONG_PRESS_MS
        };
        self.after(Duration::from_millis(delay_ms), move |this| {
            let effect = this.touch.borrow_mut().long_press(pointer, generation);
            if let Some(effect) = effect {
                this.emit_touch(effect, 0.0);
            }
        });
    }

    /// Does `act` in `delay`, unless the app is stopped by then.
    fn after(self: &Rc<Self>, delay: Duration, act: impl FnOnce(&Rc<Self>) + 'static) {
        let weak = Rc::downgrade(self);
        let deadline = Instant::now() + delay;
        wasm_bindgen_futures::spawn_local(async move {
            sleep_until(deadline).await;
            if let Some(this) = weak.upgrade()
                && !this.shell.stopped()
            {
                act(&this);
            }
        });
    }

    /// Delivers the engine input events produced by the touch gesture that began on
    /// [`Self::touched`].
    fn emit_touch(self: &Rc<Self>, effect: TouchEffect, time_ms: f64) {
        let shell = &self.shell;
        match effect {
            TouchEffect::Tap { cell } => {
                let touched = self.touched.borrow().clone();
                match touch_for(shell, cell, touched.as_ref()) {
                    TouchFor::Key(key) => shell.press_bar_key(key),
                    TouchFor::Send => shell.press_composer_send(),
                    TouchFor::Nothing => {}
                    TouchFor::App => {
                        let focus = tap_focus(shell, cell, touched.as_ref());
                        let [down, up] = touch_click(MouseButton::Left, cell, touched);
                        shell.run_gesture(down, focus);
                        shell.run(up);
                    }
                }
            }
            TouchEffect::LongPress { cell } => {
                let touched = self.touched.borrow().clone();
                match touch_for(shell, cell, touched.as_ref()) {
                    TouchFor::Key(key) => self.hold_with_finger(key),
                    TouchFor::Send | TouchFor::Nothing => {}
                    TouchFor::App => {
                        let [down, up] = touch_click(MouseButton::Right, cell, touched);
                        shell.run(down);
                        shell.run(up);
                    }
                }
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

    /// The finger of a long press is on `key` of the key bar.
    fn hold_with_finger(self: &Rc<Self>, key: BarKey) {
        if bar_hold::when_held(key) == WhenHeld::Locks {
            self.shell.long_press_bar_key(key);
            return;
        }
        let Some((number, from)) = self.touch.borrow().long_pressed() else {
            return;
        };
        let (by, now) = (HeldBy::Finger(number), Instant::now());
        let hold = BarHold::new(by, key, from, now);
        self.shell.bar_hold.set(Some(hold));
        if let Some(wait) = hold.next_step(now) {
            self.shell.press_bar_key(key);
            self.go_on(by, wait);
        }
    }

    /// The arrow that `by` holds makes its next step in `wait`, and goes on from there.
    fn go_on(self: &Rc<Self>, by: HeldBy, wait: Duration) {
        self.after(wait, move |this| {
            let Some(hold) = this.bar_hold(by) else {
                return;
            };
            let next = hold.next_step(Instant::now());
            let Some(wait) = next.filter(|_| this.is_on_its_key(&hold)) else {
                this.shell.bar_hold.set(None);
                return;
            };
            this.shell.repeat_bar_key(hold.key);
            this.go_on(by, wait);
        });
    }

    /// The key of the key bar that `by` holds, as long as it does. (With the finger it ends in all
    /// the ways a touch does, and with the session.)
    fn bar_hold(&self, by: HeldBy) -> Option<BarHold> {
        let is_down = match by {
            HeldBy::Finger(number) => {
                let touch = self.touch.borrow().long_pressed();
                touch.is_some_and(|(this, _)| this == number)
            }
            HeldBy::Mouse(number) => {
                let press = self.bar_press.get();
                press.is_some_and(|press| press.generation == number)
            }
        };
        self.shell
            .bar_hold
            .get()
            .filter(|hold| is_down && hold.by == by)
    }

    /// The same for the finger `pointer`.
    fn held_by_finger(&self, pointer: i32) -> Option<BarHold> {
        let touch = self.touch.borrow();
        let (number, _) = touch.long_pressed().filter(|_| touch.tracks(pointer))?;
        self.bar_hold(HeldBy::Finger(number))
    }

    fn is_on_its_key(&self, hold: &BarHold) -> bool {
        let Some(grid) = self.shell.grid(&self.term) else {
            return false;
        };
        hold.is_on_its_key(|(x, y)| {
            let (column, row) = grid.cell_at(x, y)?;
            self.shell.key_bar_hit(column, row)
        })
    }

    fn down(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        if shell.stopped() {
            return;
        }
        shell.cancel_glide();
        shell.field().commit_composition();
        shell.observe_pointer_type(&event.pointer_type());
        if is_touch(event) {
            shell.reset_hover_cursor();
            // One pointer at a time: ignore touch while a mouse drag or bar press is active.
            if self.held.get().is_none() && self.bar_press.get().is_none() {
                self.finger_down(event);
            }
        } else {
            self.mouse_down(event);
        }
    }

    fn finger_down(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        let pointer = event.pointer_id();
        let (x, y) = position(event);
        if event.is_primary() {
            self.pinch.borrow_mut().reset_for_primary(pointer);
            shell.viewer_reset_for_primary(pointer);
            self.touch.borrow_mut().reset_for_primary(pointer);
        }
        if dom::is_page_zoomed() {
            self.pinch.borrow_mut().clear();
            if !event.is_primary() || self.touch.borrow().is_active() {
                self.touch.borrow_mut().clear();
                return;
            }
            // Not kept: with it the browser moves the page that it zoomed.
            self.follow_finger(event, false);
            return;
        }
        let viewer = shell.viewer_interactive();
        let pinch_start = if viewer {
            self.pinch.borrow_mut().clear();
            let cell = self.cell_at(event);
            let key = cell.and_then(|(column, row)| shell.key_bar_hit(column, row));
            shell.viewer_pointer_down(pointer, (x, y), event.is_primary(), key.is_some())
        } else {
            self.pinch.borrow_mut().down(pointer, x, y, false)
        };
        if pinch_start == PinchStart::Started {
            self.touch.borrow_mut().clear();
            self.keep(event);
            return;
        }
        let blocked = if viewer {
            shell.viewer_blocks_single_touch()
        } else {
            self.pinch.borrow().blocks_single_touch()
        };
        if blocked {
            event.prevent_default();
            return;
        }
        self.follow_finger(event, true);
    }

    /// A single finger on the grid: a tap, a long press or a swipe begins.
    fn follow_finger(self: &Rc<Self>, event: &PointerEvent, keep: bool) {
        let pointer = event.pointer_id();
        let (x, y) = position(event);
        let Some(grid) = self.shell.grid(&self.term) else {
            return;
        };
        let start_cell = grid.cell_at(x, y);
        let generation = self
            .touch
            .borrow_mut()
            .down(pointer, x, y, event.time_stamp(), &grid);
        let Some(generation) = generation else {
            return;
        };
        *self.touched.borrow_mut() =
            start_cell.and_then(|(column, row)| self.shell.touched_at(column, row));
        if keep {
            self.keep(event);
        }
        self.spawn_long_press(pointer, generation, start_cell);
    }

    /// A press of the mouse or a pen.
    fn mouse_down(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        // Another pointer is dragging (touch, pinch, or another mouse/pen): this one waits.
        if self.touch.borrow().is_active()
            || self.pinch.borrow().blocks_single_touch()
            || shell.viewer_blocks_single_touch()
            || self
                .bar_press
                .get()
                .is_some_and(|press| press.pointer != event.pointer_id())
            || self
                .held
                .get()
                .is_some_and(|press| press.pointer != event.pointer_id())
        {
            return;
        }
        let Some(button) = pointer::button(event.button()) else {
            return;
        };
        let Some(cell) = self.cell_at(event) else {
            return;
        };
        if button == MouseButton::Left
            && let Some(key) = shell.key_bar_hit(cell.0, cell.1)
        {
            match bar_hold::when_held(key) {
                WhenHeld::Locks => {
                    self.keep(event);
                    self.hold_modifier(event, key);
                }
                WhenHeld::GoesOn => {
                    self.keep(event);
                    shell.press_bar_key(key);
                    self.hold_arrow(event, key);
                }
                WhenHeld::CountsOnce => {
                    event.prevent_default();
                    shell.press_bar_key(key);
                }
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
        self.keep(event);
        self.held.set(Some(Press {
            pointer: event.pointer_id(),
            button,
            cell,
            moved: false,
        }));
        shell.set_pointer_held(true);
        let gesture = if button == MouseButton::Left {
            click_focus(shell, cell)
        } else {
            GestureFocus::None
        };
        shell.run_gesture(mouse(MouseEventKind::Down(button), cell, event), gesture);
    }

    /// The mouse went down on `key` of the key bar, and may hold it.
    fn press_bar(&self, event: &PointerEvent, key: BarKey) -> BarPress {
        let generation = self.bar_press_gen.get().wrapping_add(1);
        self.bar_press_gen.set(generation);
        let press = BarPress {
            pointer: event.pointer_id(),
            key,
            generation,
        };
        self.bar_press.set(Some(press));
        press
    }

    /// `Ctrl` or `Alt` on the key bar: held long enough, it stays down for the keys after it.
    fn hold_modifier(self: &Rc<Self>, event: &PointerEvent, key: BarKey) {
        let press = self.press_bar(event, key);
        let long = Duration::from_millis(pointer::KEYBAR_LONG_PRESS_MS);
        self.after(long, move |this| {
            if this.bar_press.get() == Some(press) {
                this.bar_press.set(None);
                this.shell.long_press_bar_key(key);
            }
        });
    }

    /// An arrow of the key bar, which the mouse has pressed: held long enough, it goes on.
    fn hold_arrow(self: &Rc<Self>, event: &PointerEvent, key: BarKey) {
        let by = HeldBy::Mouse(self.press_bar(event, key).generation);
        let hold = BarHold::new(by, key, position(event), Instant::now());
        self.shell.bar_hold.set(Some(hold));
        self.go_on(by, Duration::from_millis(pointer::LONG_PRESS_MS));
    }

    fn moved(self: &Rc<Self>, event: &PointerEvent) {
        if self.shell.stopped() {
            return;
        }
        if is_touch(event) {
            self.finger_moved(event);
            return;
        }
        if let Some(press) = self.bar_pressed(event) {
            let on_key = self
                .cell_at(event)
                .and_then(|cell| self.shell.key_bar_hit(cell.0, cell.1))
                == Some(press.key);
            if !on_key {
                self.bar_press.set(None);
            }
            return;
        }
        if self.held.get().is_none() {
            refresh_hover_cursor(&self.shell, event);
        }
        let Some(press) = self.pressed(event) else {
            return;
        };
        let Some(cell) = self.cell_near(event) else {
            return;
        };
        // A drag is told cell by cell, as a terminal reports it.
        if cell == press.cell {
            return;
        }
        self.held.set(Some(Press {
            cell,
            moved: true,
            ..press
        }));
        self.shell
            .run(mouse(MouseEventKind::Drag(press.button), cell, event));
    }

    fn finger_moved(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        let pointer = event.pointer_id();
        let (x, y) = position(event);
        let time_ms = event.time_stamp();
        let page_zoomed = dom::is_page_zoomed();
        if !page_zoomed && shell.viewer_interactive() {
            self.pinch.borrow_mut().clear();
            let (cancel_touch, blocked) = shell.viewer_pointer_move(pointer, x, y);
            if cancel_touch {
                self.touch.borrow_mut().clear();
            }
            if blocked {
                return;
            }
        } else {
            let (delta, blocked) = {
                let mut p = self.pinch.borrow_mut();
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
        if let Some(mut hold) = self.held_by_finger(pointer) {
            // Off its key it lets go, also where it comes back.
            hold.at = (x, y);
            let on_it = self.is_on_its_key(&hold);
            shell.bar_hold.set(on_it.then_some(hold));
            return;
        }
        let Some(grid) = shell.grid(&self.term) else {
            return;
        };
        let effect = self
            .touch
            .borrow_mut()
            .move_to(pointer, x, y, time_ms, &grid);
        if let Some(effect) = effect {
            self.emit_touch(effect, time_ms);
        }
    }

    fn up(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        if is_touch(event) {
            self.finger_up(event);
            return;
        }
        if let Some(press) = self.bar_pressed(event) {
            self.bar_press.set(None);
            // (An arrow counted as it was pressed.)
            let waits = bar_hold::when_held(press.key) == WhenHeld::Locks;
            if waits && !shell.stopped() {
                shell.press_bar_key(press.key);
            }
            return;
        }
        let Some(press) = self.pressed(event) else {
            return;
        };
        self.held.set(None);
        shell.set_pointer_held(false);
        if shell.stopped() {
            return;
        }
        let cell = if press.moved {
            self.cell_near(event).unwrap_or(press.cell)
        } else {
            press.cell
        };
        shell.run(mouse(MouseEventKind::Up(press.button), cell, event));
        refresh_hover_cursor(shell, event);
    }

    fn finger_up(self: &Rc<Self>, event: &PointerEvent) {
        let shell = &self.shell;
        let pointer = event.pointer_id();
        let (x, y) = position(event);
        let time_ms = event.time_stamp();
        self.pinch.borrow_mut().up(pointer);
        let held = self.held_by_finger(pointer);
        if held.is_some() {
            shell.bar_hold.set(None);
        }
        let viewer_up = shell.viewer_pointer_up(pointer, x, y);
        let effect = if viewer_up.suppress_tap {
            self.touch.borrow_mut().cancel(pointer);
            None
        } else {
            self.touch.borrow_mut().up(pointer, time_ms)
        };
        if shell.stopped() {
            return;
        }
        if let Some(swipe) = viewer_up.swipe {
            let older = matches!(swipe, pointer::ViewerSwipe::Older);
            shell.run(Work::Input(InputEvent::Shell(ShellCommand::ViewerStep(
                older,
            ))));
        } else if let Some(effect) = effect {
            self.emit_touch(effect, time_ms);
        } else if let Some(mut hold) = held {
            hold.at = (x, y);
            let once = bar_hold::when_held(hold.key) == WhenHeld::CountsOnce;
            if once && self.is_on_its_key(&hold) {
                shell.press_bar_key(hold.key);
            }
        }
    }

    /// Wheel over the grid: pixel, line and page modes brought to signed whole lines. With
    /// Ctrl it is the browser's zoom. Horizontal-only wheel events still prevent default so
    /// sideways trackpad swipes cannot trigger browser back/forward navigation.
    fn wheel(self: &Rc<Self>, event: &WheelEvent) {
        let shell = &self.shell;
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
        let Some(grid) = shell.grid(&self.term) else {
            return;
        };
        let (x, y) = position(event);
        let Some(cell) = grid.cell_near(x, y) else {
            return;
        };
        let pane_key = shell.scroll_pane_key(cell.0, cell.1);
        let mut state = self.wheel.get();
        let result = state.feed(
            delta_y,
            event.delta_mode(),
            event.time_stamp(),
            pane_key,
            &grid,
        );
        self.wheel.set(state);
        if let Some(lines) = result {
            shell.run(Work::Input(InputEvent::Scroll {
                column: cell.0,
                row: cell.1,
                lines,
            }));
        }
    }
}
