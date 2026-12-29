//! Keys, clicks and scrolling in the emoji window and on the pill of quick reactions. What a key
//! means there is in `crate::emoji` (`route_picker_key`).

use std::rc::Rc;

use matrix_rat_engine::engine::{EmojiCategory, KeyEventKind};
use wasm_bindgen::JsCast;
use web_sys::{Element, Event, EventTarget, KeyboardEvent, MouseEvent, Node};

use super::EmojiOverlay;
use crate::dom;
use crate::emoji::{self, PickerKeyAction, PickerKeyCtx, PickerKeyTarget};
use crate::listener;
use crate::shell::{Shell, Work};

type Handler = fn(&Rc<Shell>, &EmojiOverlay, &Event);

impl EmojiOverlay {
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(this) = shell.emoji() else {
            return;
        };
        // The app can do without any of these: one that is not added is in the log, the others
        // go on.
        let on = |target: &EventTarget, kind: &'static str, handler: Handler| {
            let weak = Rc::downgrade(shell);
            let _ = listener::on(target, kind, move |event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    handler(&shell, emoji, &event);
                }
            });
        };

        let weak = Rc::downgrade(shell);
        this.overlay.on_click_beside(move || {
            if let Some(shell) = weak.upgrade() {
                shell.run(Work::EmojiClose);
            }
        });
        on(&this.panel, "mousedown", keep_focus_in_search);
        // What happens in the window and on the pill does not reach `#term` too.
        for kind in ["pointerdown", "click", "wheel"] {
            on(&this.panel, kind, |_, _, event| event.stop_propagation());
            on(&this.pill, kind, |_, _, event| event.stop_propagation());
        }
        on(&this.close_btn, "click", |shell, _, event| {
            taken(event);
            shell.run(Work::EmojiClose);
        });
        on(&this.search, "input", |shell, emoji, _| {
            let query = emoji.search.value();
            *emoji.last_query_synced.borrow_mut() = query.clone();
            shell.run(Work::EmojiQuery(query));
        });
        on(&this.overlay, "keydown", on_key);
        on(&this.scroll, "scroll", on_scroll);
        on(&this.scroll, "click", on_grid_click);
        // Hover on a computer changes only the footer's preview, never `last_selected`.
        on(&this.scroll, "pointerover", on_hover);
        on(&this.scroll, "pointerleave", on_hover_end);
        on(&this.tabs, "click", on_tab_click);
        on(&this.pill, "click", on_pill_click);
    }
}

/// The event was for the emoji window: the browser does nothing of its own with it, and nothing
/// else on the page hears of it.
fn taken(event: &Event) {
    event.prevent_default();
    event.stop_propagation();
}

/// The number in the attribute `name` (`data-…`) of `el` or of what it is in: which tile, tab or
/// button that is.
pub(super) fn number_at(el: &Element, name: &str) -> Option<usize> {
    let holder = el.closest(&format!("[{name}]")).ok()??;
    holder.get_attribute(name)?.parse().ok()
}

fn target_element(event: &Event) -> Option<Element> {
    event.target()?.dyn_into().ok()
}

/// A press on a button or a tile takes the focus away from `#emoji-search` otherwise; so typing
/// goes on after a click, also after one with Shift.
fn keep_focus_in_search(_: &Rc<Shell>, emoji: &EmojiOverlay, event: &Event) {
    let in_search = event
        .target()
        .and_then(|t| t.dyn_into::<Node>().ok())
        .is_some_and(|n| emoji.search.contains(Some(&n)));
    if !in_search {
        event.prevent_default();
    }
}

fn pick(
    shell: &Rc<Shell>,
    emoji: &EmojiOverlay,
    index: usize,
    keep_open: bool,
    enter: Option<KeyEventKind>,
) {
    if let Some(rev) = emoji.last_rendered_rev.get() {
        shell.run(Work::EmojiPick {
            index,
            rev,
            keep_open,
            enter,
        });
    }
}

fn key_target(emoji: &EmojiOverlay, event: &Event) -> PickerKeyTarget {
    let Some(target) = event.target() else {
        return PickerKeyTarget::Overlay;
    };
    if target
        .dyn_ref::<Node>()
        .is_some_and(|n| emoji.search.contains(Some(n)))
    {
        return PickerKeyTarget::Search;
    }
    let Some(el) = target.dyn_ref::<Element>() else {
        return PickerKeyTarget::Overlay;
    };
    if let Some(index) = number_at(el, "data-emoji-idx") {
        PickerKeyTarget::Tile(index)
    } else if el.closest("button").ok().flatten().is_some() {
        PickerKeyTarget::Button
    } else {
        PickerKeyTarget::Overlay
    }
}

/// Every key inside `#emoji-overlay`, in `#emoji-search` too.
fn on_key(shell: &Rc<Shell>, emoji: &EmojiOverlay, event: &Event) {
    let Some(ke) = event.dyn_ref::<KeyboardEvent>() else {
        return;
    };
    if ke.is_composing() || ke.key_code() == 229 {
        ke.stop_propagation();
        return;
    }
    let target = key_target(emoji, event);
    let action = emoji::route_picker_key(
        &ke.key(),
        PickerKeyCtx {
            ctrl: ke.ctrl_key(),
            alt: ke.alt_key(),
            meta: ke.meta_key(),
            shift: ke.shift_key(),
            target,
            query_empty: emoji.search.value().is_empty(),
            react_mode: emoji.last_react_mode.get(),
            sheet_mode: emoji.last_sheet_mode.get(),
        },
    );
    if action == PickerKeyAction::Native {
        ke.stop_propagation();
        return;
    }
    taken(event);
    let enter = Some(if ke.repeat() {
        KeyEventKind::Repeat
    } else {
        KeyEventKind::Press
    });
    match action {
        PickerKeyAction::Native => {}
        PickerKeyAction::Close => shell.run(Work::EmojiClose),
        PickerKeyAction::PickSelected { keep_open } => {
            if let Some(index) = emoji.last_selected.get() {
                pick(shell, emoji, index, keep_open, enter);
            }
        }
        PickerKeyAction::PickIndex { index, keep_open } => {
            pick(shell, emoji, index, keep_open, enter);
        }
        PickerKeyAction::MoveGrid { dx, dy } => {
            let focused_tile = match target {
                PickerKeyTarget::Tile(idx) => Some(idx),
                PickerKeyTarget::Search | PickerKeyTarget::Overlay | PickerKeyTarget::Button => {
                    None
                }
            };
            let next = emoji.step_visible_selection_from(
                focused_tile.or_else(|| emoji.last_selected.get()),
                dx,
                dy,
            );
            if let Some(next_idx) = next {
                emoji.apply_selection_visual(next_idx, true);
                if focused_tile.is_some() {
                    let next_btn = emoji.item_buttons.borrow().get(&next_idx).cloned();
                    if let Some(btn) = next_btn {
                        dom::focus_no_scroll(&btn);
                    }
                }
                shell.run(Work::EmojiSelect(next_idx));
            }
        }
        PickerKeyAction::StepCategory(delta) => {
            if let Some(next_cat) = emoji.step_category(delta) {
                emoji.jump_to_category(next_cat);
                shell.run(Work::EmojiCategory(next_cat));
            }
        }
    }
}

/// The tab follows the section that is in sight, and custom emoji that come into sight get their
/// pictures.
fn on_scroll(shell: &Rc<Shell>, emoji: &EmojiOverlay, _: &Event) {
    let is_searching = emoji
        .last_picker_key
        .borrow()
        .as_ref()
        .is_some_and(|k| k.is_searching);
    if !is_searching {
        let scroll_top = f64::from(emoji.scroll.scroll_top());
        let at_bottom = scroll_top + f64::from(emoji.scroll.client_height())
            >= f64::from(emoji.scroll.scroll_height()) - 2.0;
        let tops: Vec<(f64, EmojiCategory)> = emoji
            .section_headers
            .borrow()
            .iter()
            .map(|(cat, el)| (f64::from(el.offset_top()), *cat))
            .collect();
        if let Some(active_cat) = emoji::active_scroll_spy_section(&tops, scroll_top, at_bottom)
            && emoji.last_category.get() != Some(active_cat)
        {
            emoji.apply_active_tab(active_cat);
            shell.run(Work::EmojiScrollCategory(active_cat));
        }
    }
    let has_emotes = !emoji.emote_slots.borrow().is_empty();
    if has_emotes && let Some(indices) = shell.emoji_sync_visible_emotes() {
        shell.run(Work::EmojiVisibleEmotes(indices));
    }
}

/// A click in `#emoji-scroll`: the switch of a pack, or an emoji.
fn on_grid_click(shell: &Rc<Shell>, emoji: &EmojiOverlay, event: &Event) {
    let Some(target) = target_element(event) else {
        return;
    };
    if let Some(section) = number_at(&target, "data-pack-section") {
        taken(event);
        shell.run(Work::EmojiTogglePack(section));
    } else if let Some(index) = number_at(&target, "data-emoji-idx") {
        taken(event);
        let shift = event
            .dyn_ref::<MouseEvent>()
            .is_some_and(MouseEvent::shift_key);
        let keep_open = !emoji.last_react_mode.get() && (shift || emoji.last_sheet_mode.get());
        pick(shell, emoji, index, keep_open, None);
    }
}

fn on_hover(_: &Rc<Shell>, emoji: &EmojiOverlay, event: &Event) {
    if emoji.last_sheet_mode.get() {
        return;
    }
    if let Some(target) = target_element(event)
        && let Some(index) = number_at(&target, "data-emoji-idx")
    {
        emoji.update_footer(index);
    }
}

fn on_hover_end(_: &Rc<Shell>, emoji: &EmojiOverlay, _: &Event) {
    if emoji.last_sheet_mode.get() {
        return;
    }
    if let Some(sel) = emoji.last_selected.get() {
        emoji.update_footer(sel);
    } else {
        emoji.footer.set_text_content(Some(""));
    }
}

fn on_tab_click(shell: &Rc<Shell>, emoji: &EmojiOverlay, event: &Event) {
    if let Some(target) = target_element(event)
        && let Some(index) = number_at(&target, "data-cat-idx")
        && let Some(&cat) = EmojiCategory::ALL.get(index)
    {
        taken(event);
        emoji.jump_to_category(cat);
        shell.run(Work::EmojiCategory(cat));
    }
}

fn on_pill_click(shell: &Rc<Shell>, _: &EmojiOverlay, event: &Event) {
    let Some(target) = target_element(event) else {
        return;
    };
    if let Some(slot) = number_at(&target, "data-qr-slot") {
        taken(event);
        shell.run(Work::QuickReactPick(slot));
    } else if target.closest("[data-qr-more]").ok().flatten().is_some() {
        taken(event);
        shell.run(Work::QuickReactMore);
    }
}
