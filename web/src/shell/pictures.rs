//! Pictures over the grid: zooming and moving one in the viewer, and the queues in which the browser
//! decodes pictures and makes avatars small. Drawing them is in `crate::pictures_dom`.

use super::{Shell, Work};
use crate::{bitmaps, dom, pointer};
use matrix_rat_engine::engine::PictureKind;
use std::rc::Rc;

impl Shell {
    /// Arms `matchMedia("(resolution: <dpr>dppx)")` for the current `devicePixelRatio`.
    pub(crate) fn arm_dpr_watch(self: &Rc<Self>) {
        self.dpr_watch.arm(self);
    }

    /// Called when the one-shot `matchMedia("(resolution: <dpr>dppx)")` listener fires:
    /// marks the listener consumed before re-arming (so an `A -> B -> A` bounce never leaves
    /// a dead listener) and schedules one frame to repaint picture canvases.
    pub(crate) fn on_dpr_media_change(self: &Rc<Self>) {
        self.dpr_watch.on_fired();
        self.on_dpr_change();
    }

    /// Re-arms the DPR media-query watcher for the new `devicePixelRatio` and schedules
    /// one frame so picture canvases repaint at the new density without needing a resize.
    pub(crate) fn on_dpr_change(self: &Rc<Self>) {
        self.dpr_watch.arm(self);
        self.ask_frame();
    }

    /// Whether the full-screen picture viewer is open and topmost (not covered by Help or a
    /// modal popup), so touch pinch/pan gestures belong to the viewer rather than a popup.
    pub(crate) fn viewer_interactive(&self) -> bool {
        self.app
            .try_borrow()
            .map_or(self.viewer_open.get(), |app| app.viewer_interactive())
    }

    /// CSS pixel geometry and aspect-fitted `1.0x` picture size of the active viewer box,
    /// falling back to `#term`'s rectangle when no placement is drawn yet.
    pub(crate) fn viewer_box(&self) -> pointer::ViewerBox {
        let Some(term) = dom::element("term") else {
            return pointer::ViewerBox::from_rect(0.0, 0.0, 1.0, 1.0);
        };
        let tr = term.get_bounding_client_rect();
        let fallback = pointer::ViewerBox::from_rect(tr.left(), tr.top(), tr.width(), tr.height());
        let Some((cw, ch)) = self.cell_metrics.get() else {
            return fallback;
        };
        let Ok(app) = self.app.try_borrow() else {
            return fallback;
        };
        let Some(vp) = app
            .picture_placements()
            .iter()
            .find(|p| matches!(p.kind, PictureKind::Viewer))
        else {
            return fallback;
        };
        let vbox = pointer::ViewerBox::from_rect(
            tr.left() + f64::from(vp.x) * f64::from(cw),
            tr.top() + f64::from(vp.y) * f64::from(ch),
            f64::from(vp.width) * f64::from(cw),
            f64::from(vp.height) * f64::from(ch),
        );
        if let Some((src_w, src_h)) = app.picture_bitmap_size(vp.id) {
            vbox.with_image_size(src_w, src_h)
        } else {
            vbox
        }
    }

    pub(crate) fn viewer_blocks_single_touch(&self) -> bool {
        self.viewer_zoom
            .try_borrow()
            .is_ok_and(|vz| vz.blocks_single_touch())
    }

    pub(crate) fn viewer_reset_for_primary(&self, pointer: i32) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.reset_for_primary(pointer);
        }
    }

    pub(crate) fn viewer_sync_no_active_touches(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.sync_no_active_touches();
        }
    }

    pub(crate) fn viewer_clear_gesture(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.clear_gesture();
        }
    }

    /// See [`pointer::ViewerZoom::finger_down`].
    pub(crate) fn viewer_pointer_down(
        &self,
        pointer: i32,
        at: (f64, f64),
        first: bool,
        on_a_key: bool,
    ) -> pointer::PinchStart {
        let vbox = self.viewer_box();
        self.viewer_zoom
            .try_borrow_mut()
            .map_or(pointer::PinchStart::None, |mut vz| {
                vz.finger_down(pointer, at, first, on_a_key, vbox)
            })
    }

    /// Feeds a touch `pointermove` into [`Self::viewer_zoom`], scheduling one coalesced rAF
    /// viewer repaint per vsync on transform change. Returns `(cancel_touch, blocks_single_touch)`.
    pub(crate) fn viewer_pointer_move(&self, pointer: i32, x: f64, y: f64) -> (bool, bool) {
        let vbox = self.viewer_box();
        let (mv, blocked) = match self.viewer_zoom.try_borrow_mut() {
            Ok(mut vz) => (vz.move_to(pointer, x, y, vbox), vz.blocks_single_touch()),
            Err(_) => return (false, false),
        };
        if mv.changed {
            self.ask_viewer_repaint();
        }
        (mv.started_pan || mv.started_swipe, blocked)
    }

    pub(crate) fn viewer_pointer_up(&self, pointer: i32, x: f64, y: f64) -> pointer::ViewerUp {
        self.viewer_zoom.try_borrow_mut().map_or_else(
            |_| pointer::ViewerUp::default(),
            |mut vz| vz.up(pointer, x, y),
        )
    }

    pub(crate) fn viewer_pointer_cancel(&self, pointer: i32) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.cancel(pointer);
        }
    }

    pub(crate) fn viewer_gesture_start(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.start_scale();
        }
    }

    pub(crate) fn viewer_gesture_change(&self, scale: f64, client_x: f64, client_y: f64) {
        let vbox = self.viewer_box();
        let changed = self
            .viewer_zoom
            .try_borrow_mut()
            .is_ok_and(|mut vz| vz.feed_scale(scale, client_x, client_y, vbox));
        if changed {
            self.ask_viewer_repaint();
        }
    }

    pub(crate) fn viewer_gesture_end(&self) {
        if let Ok(mut vz) = self.viewer_zoom.try_borrow_mut() {
            vz.end_scale();
        }
    }

    pub(super) fn sync_pictures_only(&self) -> bool {
        if self.stopped() {
            return true;
        }
        let Some(cell_size) = self.cell_metrics.get() else {
            return true;
        };
        let (Ok(mut app), Ok(mut bitmaps), Ok(mut pictures), Ok(vz)) = (
            self.app.try_borrow_mut(),
            self.bitmaps.try_borrow_mut(),
            self.pictures.try_borrow_mut(),
            self.viewer_zoom.try_borrow(),
        ) else {
            return false;
        };
        let theme_rev = app.theme_rev();
        let animate_allowed =
            !self.document_hidden.get() && self.window_focused.get() && app.pictures_may_move();
        pictures.sync(
            &mut app,
            &mut bitmaps,
            cell_size,
            dom::device_pixel_ratio(),
            theme_rev,
            vz.transform(),
            animate_allowed,
        );
        true
    }

    pub(super) fn repaint_viewer_only(&self) {
        if !self.sync_pictures_only() {
            self.ask_viewer_repaint();
        }
    }

    pub(super) fn pump_decode_queue(self: &Rc<Self>) {
        loop {
            if self.stopped() {
                return;
            }
            let next = self
                .decode_queue
                .try_borrow_mut()
                .ok()
                .and_then(|mut q| q.pop_ready());
            let Some((generation, job)) = next else {
                return;
            };
            let weak = Rc::downgrade(self);
            wasm_bindgen_futures::spawn_local(async move {
                matrix_rat_engine::engine::yield_turn().await;
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let id = job.id;
                let stale = shell.stopped()
                    || shell
                        .decode_queue
                        .try_borrow()
                        .is_ok_and(|q| q.generation() != generation);
                if stale {
                    if let Ok(mut q) = shell.decode_queue.try_borrow_mut() {
                        let _ = q.finish_one(id);
                    }
                    shell.pump_decode_queue();
                    return;
                }
                let anim_id = job.anim_id;
                let decoded = bitmaps::decode_bitmap_keeping_blob(
                    job.bytes,
                    job.mime,
                    job.original,
                    job.target,
                    anim_id.is_some(),
                )
                .await;
                if let Some(supported) = bitmaps::resize_supported()
                    && let Ok(mut q) = shell.decode_queue.try_borrow_mut()
                {
                    q.set_resize_supported(supported);
                }
                let cancelled = shell
                    .decode_queue
                    .try_borrow_mut()
                    .is_ok_and(|mut q| q.finish_one(id));
                let mut anim_blob = None;
                let result = if let Some(shell) = weak.upgrade() {
                    let stale = cancelled
                        || shell.stopped()
                        || shell
                            .decode_queue
                            .try_borrow()
                            .is_ok_and(|q| q.generation() != generation);
                    match decoded {
                        Ok((bitmap, kept)) if stale => {
                            drop(kept);
                            bitmap.close();
                            None
                        }
                        Ok((bitmap, kept)) => {
                            let size = (bitmap.width(), bitmap.height());
                            if let Ok(mut store) = shell.bitmaps.try_borrow_mut() {
                                store.insert(id, bitmap);
                                anim_blob = anim_id.zip(kept);
                            } else {
                                drop(kept);
                                bitmap.close();
                            }
                            Some(Ok(size))
                        }
                        Err(_) if stale => None,
                        Err(reason) => Some(Err(reason)),
                    }
                } else {
                    if let Ok((bitmap, kept)) = decoded {
                        drop(kept);
                        bitmap.close();
                    }
                    None
                };
                if let Some(shell) = weak.upgrade() {
                    if let Some((anim_id, (blob, byte_len))) = anim_blob {
                        shell.keep_anim_blob(anim_id, blob, byte_len);
                    }
                    if let Some(result) = result {
                        shell.run(Work::BrowserImageDecoded { id, result });
                    }
                    shell.pump_decode_queue();
                }
            });
        }
    }

    /// Changes which pictures that move have their data kept. `change` says whose data had to
    /// go for it: those stand still on the page from here on, and the app hears of it.
    pub(super) fn change_anims(
        self: &Rc<Self>,
        change: impl FnOnce(&mut bitmaps::BitmapStore) -> Vec<u64>,
    ) {
        let Ok(mut store) = self.bitmaps.try_borrow_mut() else {
            return;
        };
        let gone = change(&mut store);
        self.show_anims_still(&gone, &mut store);
        drop(store);
        if !gone.is_empty() {
            self.run(Work::BrowserAnimEvicted(gone));
        }
    }

    /// The browser could not play the data of a picture that moves. (The app hears of it by
    /// the work that brought it, [`Work::AnimLoadFailed`].)
    pub(super) fn drop_failed_anim(&self, anim_id: u64) {
        if let Ok(mut store) = self.bitmaps.try_borrow_mut() {
            store.remove_anim_blob(anim_id);
            self.show_anims_still(&[anim_id], &mut store);
        }
    }

    /// Their data is no longer in `store`: the still picture takes the place of each.
    fn show_anims_still(&self, anim_ids: &[u64], store: &mut bitmaps::BitmapStore) {
        if !anim_ids.is_empty()
            && let Ok(mut pictures) = self.pictures.try_borrow_mut()
        {
            pictures.release_anim_ids(anim_ids, store);
        }
    }

    /// Keeps the data of a picture that moves, and tells the app whether there was room.
    pub(super) fn keep_anim_blob(
        self: &Rc<Self>,
        anim_id: u64,
        blob: web_sys::Blob,
        byte_len: usize,
    ) {
        let mut stored = false;
        self.change_anims(|store| {
            let outcome = store.insert_anim_blob(anim_id, blob, byte_len);
            stored = outcome.stored;
            outcome.evicted
        });
        self.run(if stored {
            Work::BrowserAnimStored(anim_id)
        } else {
            Work::BrowserAnimNoRoom(anim_id)
        });
    }

    /// Drains [`Self::avatar_downscale_queue`] strictly one avatar at a time (`H1`),
    /// skipping evicted/superseded jobs (`images N1`), bounding each job with
    /// [`bitmaps::AVATAR_DOWNSCALE_TIMEOUT`] so one hung decode never stalls the queue
    /// (`images N2`), and dropping stale results after logout or stop.
    pub(super) fn pump_avatar_downscale_queue(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let next = self
            .avatar_downscale_queue
            .try_borrow_mut()
            .ok()
            .and_then(|mut q| {
                q.pop_ready_matching(|job_id| {
                    self.app
                        .try_borrow()
                        .is_ok_and(|app| app.has_pending_avatar_rescale(job_id))
                })
            });
        let Some((generation, job)) = next else {
            return;
        };
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            matrix_rat_engine::engine::yield_turn().await;
            let Some(shell) = weak.upgrade() else {
                return;
            };
            let id = job.id;
            let stale = shell.stopped()
                || shell
                    .avatar_downscale_queue
                    .try_borrow()
                    .is_ok_and(|q| q.generation() != generation)
                || !shell
                    .app
                    .try_borrow()
                    .is_ok_and(|app| app.has_pending_avatar_rescale(id));
            if stale {
                if let Ok(mut q) = shell.avatar_downscale_queue.try_borrow_mut() {
                    q.finish_one(id);
                }
                shell.pump_avatar_downscale_queue();
                return;
            }
            let result = bitmaps::run_avatar_downscale_with_deadline(
                bitmaps::downscale_avatar_blob(job.payload, job.original, job.crop),
                matrix_rat_engine::engine::sleep_until(
                    matrix_rat_engine::engine::Instant::now() + bitmaps::AVATAR_DOWNSCALE_TIMEOUT,
                ),
            )
            .await;
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if let Ok(mut q) = shell.avatar_downscale_queue.try_borrow_mut() {
                q.finish_one(id);
            }
            let stale = shell.stopped()
                || shell
                    .avatar_downscale_queue
                    .try_borrow()
                    .is_ok_and(|q| q.generation() != generation);
            if !stale {
                shell.run(Work::BrowserAvatarScaled { id, result });
            }
            shell.pump_avatar_downscale_queue();
        });
    }
}
