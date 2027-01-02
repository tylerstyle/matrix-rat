//! What lies over the grid or plays beside it: the video player, the emoji window, sound, a voice
//! recording. And the phone's Back, which closes the keyboard or what is open instead of leaving the
//! page.

use super::{Shell, Work};
use crate::{audio_dom, back, dom, emoji_dom, page, video_dom, voice_dom};
use matrix_rat_engine::engine::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use std::rc::Rc;

impl Shell {
    pub(crate) fn audio(&self) -> Option<Rc<audio_dom::AudioOut>> {
        self.audio.try_borrow().ok().and_then(|slot| slot.clone())
    }

    pub(crate) fn audio_active(&self) -> bool {
        self.audio().is_some_and(|out| out.has_media_session())
    }

    pub(crate) fn video(&self) -> Option<&video_dom::VideoOut> {
        self.video.as_ref()
    }

    pub(crate) fn emoji(&self) -> Option<&emoji_dom::EmojiOverlay> {
        self.emoji.as_ref()
    }

    pub(crate) fn emoji_interactive(&self) -> bool {
        self.emoji
            .as_ref()
            .is_some_and(emoji_dom::EmojiOverlay::is_picker_open)
    }

    pub(crate) fn emoji_sync_visible_emotes(&self) -> Option<Vec<usize>> {
        let emoji = self.emoji()?;
        let app = self.app.try_borrow().ok()?;
        emoji.sync_visible_emotes(&app, false)
    }

    pub(crate) fn clear_emoji(&self) {
        if let Some(out) = self.emoji() {
            out.clear();
        }
    }

    /// Takes the emoji window and the quick reactions off the page at once, and closes them in
    /// the engine too (`pagehide`), so that a draw after it does not open them again, with the
    /// message, and light up and announce the emoji that was tapped last.
    pub(crate) fn close_emoji_and_notify(self: &Rc<Self>) {
        self.clear_emoji();
        self.run(Work::EmojiClose);
    }

    pub(crate) fn video_active(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(video_dom::VideoOut::has_media_session)
    }

    pub(crate) fn video_interactive(&self) -> bool {
        self.app
            .try_borrow()
            .map_or(self.video_interactive.get(), |app| app.video_interactive())
    }

    pub(crate) fn pause_video(&self) {
        if let Some(out) = self.video() {
            out.pause();
        }
    }

    pub(crate) fn close_video(&self, drop_silent: bool) {
        if let Some(out) = self.video() {
            out.close(drop_silent, self.audio_active());
            out.sync(None, false, 0.0);
        }
        self.video_interactive.set(false);
    }

    /// Closes the DOM video overlay synchronously and clears the engine's video state
    /// (`pagehide` / bfcache) so a subsequent draw or bfcache restore cannot re-open a
    /// dead `<video>` without a `src` or `Blob`.
    pub(crate) fn close_video_and_notify(self: &Rc<Self>, drop_silent: bool) {
        self.close_video(drop_silent);
        self.run(Work::CloseVideo);
    }

    pub(crate) fn voice(&self) -> &voice_dom::VoiceRecorder {
        &self.voice
    }

    /// Cancels any running browser voice recording synchronously and clears the engine's
    /// active take (`pagehide` / bfcache) so restoring the page cannot stick in `Saving`.
    pub(crate) fn cancel_recording_and_notify(self: &Rc<Self>) {
        self.voice.cancel();
        self.run(Work::CancelRecording);
    }

    /// Stops the sound that plays, and lets its `Blob` go (logout, `pagehide`): the app
    /// hears that it stopped. With `close`, the element's silent clip goes too.
    pub(crate) fn stop_audio(self: &Rc<Self>, close: bool) {
        let Some(out) = self.audio() else {
            return;
        };
        let video_active = self.video_active();
        let ended = if close {
            out.close(video_active)
        } else {
            out.stop(video_active)
        };
        if let Some(update) = ended {
            self.run(Work::Audio(update));
        }
    }

    pub(super) fn sync_overlay_history(self: &Rc<Self>) {
        if self.stopped() || self.overlay_history.get().is_disabled() {
            return;
        }
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        let overlay_open = app.has_dismissible_overlay();
        drop(app);
        if self.use_close_watcher {
            self.sync_close_watcher(overlay_open);
            return;
        }
        let mut history = self.overlay_history.get();
        let action = history.sync(overlay_open);
        self.overlay_history.set(history);
        self.apply_overlay_history_action(action);
    }

    fn sync_close_watcher(self: &Rc<Self>, overlay_open: bool) {
        if overlay_open {
            if self.close_watcher_failed.get() {
                return;
            }
            let Ok(slot) = self.close_watcher.try_borrow() else {
                return;
            };
            if slot.is_some() {
                return;
            }
            drop(slot);
            let id = self.close_watcher_seq.get().wrapping_add(1);
            self.close_watcher_seq.set(id);
            let weak = Rc::downgrade(self);
            match dom::ActiveCloseWatcher::create(move || {
                if let Some(shell) = weak.upgrade() {
                    shell.on_close_watcher_close(id);
                }
            }) {
                Some(watcher) => {
                    if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
                        *slot = Some(watcher);
                    }
                }
                None => {
                    self.close_watcher_failed.set(true);
                    dom::log_kind("a close watcher could not be made");
                }
            }
        } else {
            self.close_watcher_failed.set(false);
            if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
                slot.take();
            }
        }
    }

    fn on_close_watcher_close(self: &Rc<Self>, id: u64) {
        if self.stopped()
            || self.overlay_history.get().is_disabled()
            || self.close_watcher_seq.get() != id
        {
            return;
        }
        // Drop the consumed watcher first, so that sync_overlay_history() creates a fresh
        // CloseWatcher if an overlay remains open.
        if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
            slot.take();
        }
        self.on_back();
    }

    /// The phone's Back, which the page was asked for: it closes the keyboard or, as `Esc` does,
    /// what is open in the app ([`back`]).
    fn on_back(self: &Rc<Self>) {
        // The phone may have closed its keyboard since the page last looked.
        self.recheck_viewport();
        let keyboard = self
            .viewport_watch
            .as_ref()
            .map(|watch| watch.keyboard())
            .unwrap_or_default();
        let mut back = self.back.get();
        let closes = back.pressed(keyboard, dom::text_control_focused());
        self.back.set(back);
        match closes {
            back::Closes::Keyboard => {
                // (`Esc` ends by itself what still scrolls.)
                self.cancel_glide();
                dom::leave_text_control();
                // (Nobody else looks again after the search for an emoji lost the focus.)
                self.recheck_viewport_after_blur();
                // What is open stays, so the next Back is for the page, too.
                self.sync_overlay_history();
            }
            back::Closes::Window => self.run(Work::Input(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))),
        }
    }

    fn apply_overlay_history_action(&self, action: page::HistoryAction) {
        match action {
            page::HistoryAction::None | page::HistoryAction::Back => {}
            page::HistoryAction::PushSentinel => {
                if !dom::push_overlay_history_sentinel() {
                    let mut history = self.overlay_history.get();
                    history.on_push_failed();
                    self.overlay_history.set(history);
                }
            }
            page::HistoryAction::PopSentinel => {
                if !dom::pop_overlay_history_sentinel() {
                    let mut history = self.overlay_history.get();
                    history.on_back_failed();
                    self.overlay_history.set(history);
                }
            }
        }
    }

    pub(super) fn disable_overlay_history(&self) {
        let mut history = self.overlay_history.get();
        history.disable();
        self.overlay_history.set(history);
        self.close_watcher_failed.set(false);
        if let Ok(mut slot) = self.close_watcher.try_borrow_mut() {
            slot.take();
        }
    }

    /// Handles browser `popstate` (Android Back fallback on browsers without
    /// `CloseWatcher`): does what Back does when our single sentinel
    /// is popped, or ignores synthetic `popstate` events from our own sentinel cleanup.
    pub(crate) fn on_popstate(self: &Rc<Self>, is_sentinel_state: bool) {
        if self.stopped() || self.use_close_watcher {
            return;
        }
        let mut history = self.overlay_history.get();
        let action = history.on_popstate(is_sentinel_state);
        self.overlay_history.set(history);
        match action {
            page::HistoryAction::Back => self.on_back(),
            page::HistoryAction::None
            | page::HistoryAction::PushSentinel
            | page::HistoryAction::PopSentinel => self.apply_overlay_history_action(action),
        }
    }
}
