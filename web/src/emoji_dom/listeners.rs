//! Keys, clicks and scrolling in the emoji window and on the pill of quick reactions. What a key
//! means there is in `crate::emoji` (`route_picker_key`).

use std::rc::Rc;

use matrix_rat_engine::engine::{EmojiCategory, KeyEventKind};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Element, Event, FocusOptions, KeyboardEvent, MouseEvent, Node};

use super::EmojiOverlay;
use crate::emoji::{self, PickerKeyAction, PickerKeyCtx, PickerKeyTarget};
use crate::shell::{Shell, Work};

impl EmojiOverlay {
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(this) = shell.emoji() else {
            return;
        };

        // Backdrop press+click guard matching `#video-overlay`.
        {
            let weak = Rc::downgrade(shell);
            let overlay_val: JsValue = this.overlay.clone().into();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let on_backdrop = ev
                    .target()
                    .is_some_and(|target| JsValue::from(target) == overlay_val);
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    emoji.backdrop_down.set(on_backdrop);
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("pointerdown", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    emoji.backdrop_down.set(false);
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("pointercancel", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let overlay_val: JsValue = this.overlay.clone().into();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(emoji) = shell.emoji()
                {
                    let pressed = emoji.backdrop_down.replace(false);
                    if pressed
                        && ev
                            .target()
                            .is_some_and(|target| JsValue::from(target) == overlay_val)
                    {
                        shell.run(Work::EmojiClose);
                    }
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Prevent mousedown on buttons/tiles inside `#emoji-panel` from stealing focus
        // away from `#emoji-search` (keeps typing working after Shift+click and clicks).
        {
            let search = this.search.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let in_search = ev
                    .target()
                    .and_then(|t| t.dyn_into::<Node>().ok())
                    .is_some_and(|n| search.contains(Some(&n)));
                if !in_search {
                    ev.prevent_default();
                }
            });
            let _ = this
                .panel
                .add_event_listener_with_callback("mousedown", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Prevent pointer/wheel/touch inside panel and pill from leaking to `#term`.
        for kind in ["pointerdown", "click", "wheel"] {
            let panel_cb = Closure::<dyn FnMut(Event)>::new(|ev: Event| {
                ev.stop_propagation();
            });
            let _ = this
                .panel
                .add_event_listener_with_callback(kind, panel_cb.as_ref().unchecked_ref());
            panel_cb.forget();

            let pill_cb = Closure::<dyn FnMut(Event)>::new(|ev: Event| {
                ev.stop_propagation();
            });
            let _ = this
                .pill
                .add_event_listener_with_callback(kind, pill_cb.as_ref().unchecked_ref());
            pill_cb.forget();
        }

        // Done/Close button.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                ev.prevent_default();
                ev.stop_propagation();
                if let Some(shell) = weak.upgrade() {
                    shell.run(Work::EmojiClose);
                }
            });
            let _ = this
                .close_btn
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Live search input.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let query = emoji.search.value();
                *emoji.last_query_synced.borrow_mut() = query.clone();
                shell.run(Work::EmojiQuery(query));
            });
            let _ = this
                .search
                .add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Keyboard handling inside `#emoji-overlay` (including `#emoji-search`).
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(ke) = ev.dyn_ref::<KeyboardEvent>() else {
                    return;
                };
                if ke.is_composing() || ke.key_code() == 229 {
                    ke.stop_propagation();
                    return;
                }
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let target = match ev.target() {
                    Some(t) => {
                        if t.dyn_ref::<Node>()
                            .is_some_and(|n| emoji.search.contains(Some(n)))
                        {
                            PickerKeyTarget::Search
                        } else if let Some(el) = t.dyn_ref::<Element>() {
                            if let Ok(Some(cell_el)) = el.closest("[data-emoji-idx]")
                                && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                                && let Ok(idx) = raw.parse::<usize>()
                            {
                                PickerKeyTarget::Tile(idx)
                            } else if el.closest("button").ok().flatten().is_some() {
                                PickerKeyTarget::Button
                            } else {
                                PickerKeyTarget::Overlay
                            }
                        } else {
                            PickerKeyTarget::Overlay
                        }
                    }
                    None => PickerKeyTarget::Overlay,
                };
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
                let enter = Some(if ke.repeat() {
                    KeyEventKind::Repeat
                } else {
                    KeyEventKind::Press
                });
                match action {
                    PickerKeyAction::Close => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        shell.run(Work::EmojiClose);
                    }
                    PickerKeyAction::PickSelected { keep_open } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let (Some(index), Some(rev)) =
                            (emoji.last_selected.get(), emoji.last_rendered_rev.get())
                        {
                            shell.run(Work::EmojiPick {
                                index,
                                rev,
                                keep_open,
                                enter,
                            });
                        }
                    }
                    PickerKeyAction::PickIndex { index, keep_open } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let Some(rev) = emoji.last_rendered_rev.get() {
                            shell.run(Work::EmojiPick {
                                index,
                                rev,
                                keep_open,
                                enter,
                            });
                        }
                    }
                    PickerKeyAction::MoveGrid { dx, dy } => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        let focused_tile = match target {
                            PickerKeyTarget::Tile(idx) => Some(idx),
                            PickerKeyTarget::Search
                            | PickerKeyTarget::Overlay
                            | PickerKeyTarget::Button => None,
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
                                    let opts = FocusOptions::new();
                                    opts.set_prevent_scroll(true);
                                    if btn.focus_with_options(&opts).is_err() {
                                        let _ = btn.focus();
                                    }
                                }
                            }
                            shell.run(Work::EmojiSelect(next_idx));
                        }
                    }
                    PickerKeyAction::StepCategory(delta) => {
                        ke.prevent_default();
                        ke.stop_propagation();
                        if let Some(next_cat) = emoji.step_category(delta) {
                            emoji.jump_to_category(next_cat);
                            shell.run(Work::EmojiCategory(next_cat));
                        }
                    }
                    PickerKeyAction::Native => {
                        ke.stop_propagation();
                    }
                }
            });
            let _ = this
                .overlay
                .add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Scroll-spy + viewport-driven custom emoji mounting on `#emoji-scroll`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let is_searching = emoji
                    .last_picker_key
                    .borrow()
                    .as_ref()
                    .is_some_and(|k| k.is_searching);
                if !is_searching {
                    let scroll_top = f64::from(emoji.scroll.scroll_top());
                    let at_bottom = f64::from(emoji.scroll.scroll_top())
                        + f64::from(emoji.scroll.client_height())
                        >= f64::from(emoji.scroll.scroll_height()) - 2.0;
                    let tops: Vec<(f64, EmojiCategory)> = emoji
                        .section_headers
                        .borrow()
                        .iter()
                        .map(|(cat, el)| (f64::from(el.offset_top()), *cat))
                        .collect();
                    if let Some(active_cat) =
                        emoji::active_scroll_spy_section(&tops, scroll_top, at_bottom)
                        && emoji.last_category.get() != Some(active_cat)
                    {
                        emoji.apply_active_tab(active_cat);
                        shell.run(Work::EmojiScrollCategory(active_cat));
                    }
                }
                let changed_visible = if !emoji.emote_slots.borrow().is_empty() {
                    shell.emoji_sync_visible_emotes()
                } else {
                    None
                };
                if let Some(indices) = changed_visible {
                    shell.run(Work::EmojiVisibleEmotes(indices));
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("scroll", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#emoji-scroll` (handles both emoji tiles and pack toggles).
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(toggle_el)) = target.closest("[data-pack-section]")
                    && let Some(raw) = toggle_el.get_attribute("data-pack-section")
                    && let Ok(sec_idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::EmojiTogglePack(sec_idx));
                    return;
                }
                if let Ok(Some(cell_el)) = target.closest("[data-emoji-idx]")
                    && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                    && let Ok(idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    let shift = ev
                        .dyn_ref::<MouseEvent>()
                        .is_some_and(MouseEvent::shift_key);
                    let keep_open =
                        !emoji.last_react_mode.get() && (shift || emoji.last_sheet_mode.get());
                    if let Some(rev) = emoji.last_rendered_rev.get() {
                        shell.run(Work::EmojiPick {
                            index: idx,
                            rev,
                            keep_open,
                            enter: None,
                        });
                    }
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Hover preview on desktop (`pointerover` / `pointerleave`) updates only the
        // footer preview, never `last_selected`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                if emoji.last_sheet_mode.get() {
                    return;
                }
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(cell_el)) = target.closest("[data-emoji-idx]")
                    && let Some(raw) = cell_el.get_attribute("data-emoji-idx")
                    && let Ok(idx) = raw.parse::<usize>()
                {
                    emoji.update_footer(idx);
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("pointerover", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                if emoji.last_sheet_mode.get() {
                    return;
                }
                if let Some(sel) = emoji.last_selected.get() {
                    emoji.update_footer(sel);
                } else {
                    emoji.footer.set_text_content(Some(""));
                }
            });
            let _ = this
                .scroll
                .add_event_listener_with_callback("pointerleave", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#emoji-tabs`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(emoji) = shell.emoji() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(tab_el)) = target.closest("[data-cat-idx]")
                    && let Some(raw) = tab_el.get_attribute("data-cat-idx")
                    && let Ok(cat_idx) = raw.parse::<usize>()
                    && let Some(&cat) = EmojiCategory::ALL.get(cat_idx)
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    emoji.jump_to_category(cat);
                    shell.run(Work::EmojiCategory(cat));
                }
            });
            let _ = this
                .tabs
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Delegated click handler on `#quick-react-pill`.
        {
            let weak = Rc::downgrade(shell);
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if let Ok(Some(btn)) = target.closest("[data-qr-slot]")
                    && let Some(raw) = btn.get_attribute("data-qr-slot")
                    && let Ok(idx) = raw.parse::<usize>()
                {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::QuickReactPick(idx));
                    return;
                }
                if target.closest("[data-qr-more]").ok().flatten().is_some() {
                    ev.prevent_default();
                    ev.stop_propagation();
                    shell.run(Work::QuickReactMore);
                }
            });
            let _ = this
                .pill
                .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }
    }
}
