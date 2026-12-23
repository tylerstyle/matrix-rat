//! DOM layer for browser picture avatars (`#avatars`).
//!
//! Renders one `<div class="mr-avatar ..."><img class="mr-avatar-img" src="blob:..."></div>`
//! per active [`AvatarPlacement`] backed by a bounded LRU cache of PNG `blob:` object URLs
//! (one URL per decoded avatar id). On iOS, room pictures drawn on canvases showed other
//! rooms' pictures, one torn across, after a room was entered and left quickly (suspected:
//! WebKit reusing canvas backing stores); native `<img>` elements take `<canvas>` and
//! `putImageData` out of the avatar path.
//!
//! Positions and clips tiles strictly via CSS custom properties (`--mr-av-x/y/w/h`,
//! `--mr-av-total-h`, `--mr-av-skip` multiplied by `--mr-cell-w/h` in `style.css` — CSSOM
//! only, no inline `style="..."` attributes), reuses DOM elements across scrolling and
//! clip-edge transitions, revokes every `blob:` URL on eviction/prune/failure/logout/stop,
//! reports encode/URL/attach/`error` failures back to the engine so the initial tile stays
//! visible during retry cooldown, and performs zero DOM work on steady frames.

use std::rc::Rc;

use matrix_rat_engine::engine::{App, BackdropRect};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, Event, HtmlElement, HtmlImageElement, Url};

use crate::audio_dom;
use crate::avatars::{self, AvatarKey, AvatarSlots, AvatarsClipCache, SlotGeometry, SlotOps};
use crate::dom;

struct AvatarSlot {
    wrapper: HtmlElement,
    img: HtmlImageElement,
    on_load: Option<Closure<dyn FnMut(Event)>>,
    on_error: Option<Closure<dyn FnMut(Event)>>,
    geom: SlotGeometry,
}

impl AvatarSlot {
    fn apply_geometry(&mut self, next: SlotGeometry) {
        if self.geom == next {
            return;
        }
        let style = self.wrapper.style();
        if self.geom.x != next.x {
            let _ = style.set_property("--mr-av-x", &next.x.to_string());
        }
        if self.geom.y != next.y {
            let _ = style.set_property("--mr-av-y", &next.y.to_string());
        }
        if self.geom.w != next.w {
            let _ = style.set_property("--mr-av-w", &next.w.to_string());
        }
        if self.geom.h != next.h {
            let _ = style.set_property("--mr-av-h", &next.h.to_string());
        }
        if self.geom.total_rows != next.total_rows {
            let _ = style.set_property("--mr-av-total-h", &next.total_rows.to_string());
        }
        if self.geom.skip != next.skip {
            let _ = style.set_property("--mr-av-skip", &next.skip.to_string());
        }
        if self.geom.kind != next.kind {
            let classes = self.wrapper.class_list();
            let _ = classes.remove_1(avatars::kind_class(self.geom.kind));
            let _ = classes.add_1(avatars::kind_class(next.kind));
        }
        let prev_clip = self.geom.clip_edge();
        let next_clip = next.clip_edge();
        if prev_clip != next_clip {
            let classes = self.wrapper.class_list();
            if let Some(old) = prev_clip.class_name() {
                let _ = classes.remove_1(old);
            }
            if let Some(new) = next_clip.class_name() {
                let _ = classes.add_1(new);
            }
        }
        self.geom = next;
    }

    fn destroy(self) {
        if let Some(cb) = self.on_load {
            let _ = self
                .img
                .remove_event_listener_with_callback("load", cb.as_ref().unchecked_ref());
        }
        if let Some(cb) = self.on_error {
            let _ = self
                .img
                .remove_event_listener_with_callback("error", cb.as_ref().unchecked_ref());
        }
        // Remove the attribute (never set `src=""`, which resolves to the page URL and
        // fires an error event) before detaching.
        let _ = self.img.remove_attribute("src");
        self.wrapper.remove();
    }
}

struct DomOps<'a> {
    container: &'a Element,
    on_load: Option<&'a Rc<dyn Fn(u64)>>,
    on_error: Option<&'a Rc<dyn Fn(u64)>>,
}

impl SlotOps<AvatarSlot, String> for DomOps<'_> {
    fn create_url(&mut self, bytes: &[u8], mime: &'static str) -> Option<String> {
        let blob = audio_dom::blob_from_bytes(bytes, mime)?;
        Url::create_object_url_with_blob(&blob).ok()
    }

    fn revoke_url(&mut self, url: String) {
        let _ = Url::revoke_object_url(&url);
    }

    fn apply_geometry(&mut self, slot: &mut AvatarSlot, geom: SlotGeometry) {
        slot.apply_geometry(geom);
    }

    fn create(&mut self, key: AvatarKey, url: &String, geom: SlotGeometry) -> Option<AvatarSlot> {
        let document = dom::document()?;
        let wrapper: HtmlElement = document.create_element("div").ok()?.dyn_into().ok()?;
        let img: HtmlImageElement = document.create_element("img").ok()?.dyn_into().ok()?;

        let classes = wrapper.class_list();
        let _ = classes.add_2("mr-avatar", avatars::kind_class(geom.kind));
        if let Some(clip) = geom.clip_edge().class_name() {
            let _ = classes.add_1(clip);
        }

        let style = wrapper.style();
        let _ = style.set_property("--mr-av-x", &geom.x.to_string());
        let _ = style.set_property("--mr-av-y", &geom.y.to_string());
        let _ = style.set_property("--mr-av-w", &geom.w.to_string());
        let _ = style.set_property("--mr-av-h", &geom.h.to_string());
        let _ = style.set_property("--mr-av-total-h", &geom.total_rows.to_string());
        let _ = style.set_property("--mr-av-skip", &geom.skip.to_string());

        let _ = img.class_list().add_1("mr-avatar-img");
        let _ = img.set_attribute("alt", "");
        let _ = img.set_attribute("draggable", "false");
        let _ = img.set_attribute("decoding", "sync");

        let on_load = self.on_load.and_then(|handler| {
            let handler = Rc::clone(handler);
            let id = key.avatar_id;
            let cb = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
                handler(id);
            });
            img.add_event_listener_with_callback("load", cb.as_ref().unchecked_ref())
                .ok()
                .map(|()| cb)
        });
        let on_error = self.on_error.and_then(|handler| {
            let handler = Rc::clone(handler);
            let id = key.avatar_id;
            let cb = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
                handler(id);
            });
            img.add_event_listener_with_callback("error", cb.as_ref().unchecked_ref())
                .ok()
                .map(|()| cb)
        });
        img.set_src(url);

        if wrapper.append_child(&img).is_err() || self.container.append_child(&wrapper).is_err() {
            if let Some(cb) = on_load {
                let _ =
                    img.remove_event_listener_with_callback("load", cb.as_ref().unchecked_ref());
            }
            if let Some(cb) = on_error {
                let _ =
                    img.remove_event_listener_with_callback("error", cb.as_ref().unchecked_ref());
            }
            let _ = img.remove_attribute("src");
            return None;
        }
        Some(AvatarSlot {
            wrapper,
            img,
            on_load,
            on_error,
            geom,
        })
    }

    fn destroy(&mut self, slot: AvatarSlot) {
        slot.destroy();
    }
}

pub(crate) struct AvatarLayer {
    container: HtmlElement,
    state: AvatarSlots<AvatarSlot, String>,
    clip_cache: AvatarsClipCache,
    on_load: Option<Rc<dyn Fn(u64)>>,
    on_error: Option<Rc<dyn Fn(u64)>>,
}

impl AvatarLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container: HtmlElement = dom::element("avatars")
            .and_then(|el| el.dyn_into().ok())
            .ok_or("no #avatars")?;
        Ok(Self {
            container,
            state: AvatarSlots::default(),
            clip_cache: AvatarsClipCache::default(),
            on_load: None,
            on_error: None,
        })
    }

    /// Registers a callback invoked when an active avatar `<img>` fires its `load` event
    /// so retry backoff resets only after actual image decoding succeeds (`M2`).
    pub(crate) fn set_on_load(&mut self, cb: Rc<dyn Fn(u64)>) {
        self.on_load = Some(cb);
    }

    /// Registers a callback invoked if an active avatar `<img>` fires an `error` event.
    pub(crate) fn set_on_error(&mut self, cb: Rc<dyn Fn(u64)>) {
        self.on_error = Some(cb);
    }

    /// Whether `id` currently has an active mounted avatar slot.
    pub(crate) fn contains_avatar(&self, id: u64) -> bool {
        self.state.contains_avatar(id)
    }

    /// Mirrors `app.avatar_placements()` into `#avatars`, skipping all DOM work when
    /// placements are unchanged, destroying every slot and revoking the cached URL of any
    /// failed avatar id before updating `last_placements`, and reporting immediate
    /// slot-creation failures back to `app`.
    pub(crate) fn sync(&mut self, app: &mut App) {
        let mut ops = DomOps {
            container: &self.container,
            on_load: self.on_load.as_ref(),
            on_error: self.on_error.as_ref(),
        };
        let _ = self.state.sync_with_host(app, &mut ops);
    }

    /// Destroys active slots and revokes any cached `blob:` URL for `id` (on `<img>`
    /// `error`), returning whether `id` was still active or cached.
    pub(crate) fn invalidate_id(&mut self, id: u64) -> bool {
        let mut ops = DomOps {
            container: &self.container,
            on_load: self.on_load.as_ref(),
            on_error: self.on_error.as_ref(),
        };
        self.state.invalidate_id(id, &mut ops)
    }

    /// Updates `#avatars`'s `--mr-avatars-clip` custom property with a CSP-clean CSS
    /// `clip-path: path(evenodd, ...)` cutout around non-dimming overlays, skipping all DOM
    /// reads when `cutouts` is empty and all DOM writes on steady frames.
    pub(crate) fn sync_clip(
        &mut self,
        cutouts: &[BackdropRect],
        screen: (u16, u16),
        cell_size: (f32, f32),
    ) {
        if cutouts.is_empty() {
            if self.clip_cache.clear() {
                let _ = self.container.style().remove_property("--mr-avatars-clip");
            }
            return;
        }
        let container_px = (
            f64::from(self.container.client_width()).max(0.0),
            f64::from(self.container.client_height()).max(0.0),
        );
        let outer_px = avatars::avatars_clip_outer_px(screen, cell_size, container_px);
        match self.clip_cache.update(cutouts, cell_size, outer_px) {
            None => {}
            Some(Some(value)) => {
                let _ = self
                    .container
                    .style()
                    .set_property("--mr-avatars-clip", &value);
            }
            Some(None) => {
                let _ = self.container.style().remove_property("--mr-avatars-clip");
            }
        }
    }

    /// Removes every avatar `<div><img></div>`, revokes every cached `blob:` URL, and
    /// clears `--mr-avatars-clip` (on logout, need-login, need-reauth, or shell stop).
    pub(crate) fn clear(&mut self) {
        if self.clip_cache.clear() {
            let _ = self.container.style().remove_property("--mr-avatars-clip");
        }
        let mut ops = DomOps {
            container: &self.container,
            on_load: self.on_load.as_ref(),
            on_error: self.on_error.as_ref(),
        };
        self.state.clear(&mut ops);
    }
}
