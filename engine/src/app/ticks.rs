//! What happens by itself as time passes: the shell calls `App::on_tick` a few times a second, and
//! what waited for its moment is done then. Also what a sleep of the machine and a new day on the
//! clock change.

use std::time::Duration;

use super::{App, drafts, saved};
use crate::app::notices::COUNT_NOTICE_WAIT;
use crate::app::status::{TOAST_LONG_TIME, TOAST_SHORT, TOAST_TIME};
use crate::app::timeline::older_retry_pause;
use crate::time::Instant;

impl App {
    pub fn on_tick(&mut self) {
        self.by_itself(Self::tick);
    }

    fn tick(&mut self) {
        // The browser has its own (page shown again, back online).
        if !self.platform.is_browser() {
            self.clock_tick(Instant::now(), crate::time::SystemTime::now());
        }
        self.date_tick();
        self.time_zone_tick();
        self.tick_fs_queries();
        self.files_out_tick();
        self.older_retry_tick(crate::time::Instant::now());
        self.verify_tick();
        self.tell_later_tick();
        self.ended_tick();
        self.waited_tick();
        self.queued_tick();
        self.made_chat_tick();
        // Also after a window closed by itself (`on_event` sees the others close).
        self.gallery_back();
        self.end_lost_gallery_walk();
        self.resume_timeline_viewer();
        self.maybe_open_startup_target();
        self.recovery_prompt_tick();
        self.recovery_tick();
        self.devices_watch();
        self.keywords_watch();
        self.identity_watch();
        self.saved_tick(saved::TEXT_WAIT);
        self.tick_global_search();
        self.release_count_notices(COUNT_NOTICE_WAIT);
        self.hear_late_drafts();
        self.save_idle_draft(drafts::IDLE);
        self.edits_tick();
        self.first_room_tick();
        self.settle_unread_line();
        self.code_colours_tick();
        let over = self.toast.as_ref().is_some_and(|(text, since)| {
            let long = self.toast_truncated || crate::text::width(text) > TOAST_SHORT;
            since.elapsed() >= if long { TOAST_LONG_TIME } else { TOAST_TIME }
        });
        if over {
            self.toast = None;
            self.toast_truncated = false;
            self.toast_room = None;
            self.dirty = true;
        }
        if self.images.tick() {
            self.dirty = true;
        }
        self.audio_tick();
        self.video_tick();
        self.recording_tick();
        self.hide_left_replaced();
    }

    /// The terminal asks the worker to see to the sync when the clocks say the machine
    /// slept (the wall clock went on, the monotonic one stood still, and with it every
    /// timer of the worker, its watchdog's too) or the app was stopped (Ctrl-Z): both went
    /// on, but no tick came for long. A wall clock set back says nothing.
    pub(super) fn clock_tick(&mut self, mono: Instant, wall: crate::time::SystemTime) {
        let Some((last_mono, last_wall)) = self.clock_seen.replace((mono, wall)) else {
            return;
        };
        let mono_gap = mono.saturating_duration_since(last_mono);
        let wall_gap = wall.duration_since(last_wall).unwrap_or_default();
        let woke = mono_gap >= CLOCK_JUMP || wall_gap.saturating_sub(mono_gap) >= CLOCK_JUMP;
        // A worker stopped or starting again has no sync to see to (nor has the demo).
        if woke && !self.platform.is_browser() && !self.logged_out && self.worker_live() {
            tracing::info!("the clock jumped: seeing to the sync");
            self.nudge_sync();
        }
    }

    /// Older history that could not be loaded is asked for again once its pause is over
    /// (if it is still on screen and the view is not full; in a full one scrolling up
    /// asks, and the note stays until then): the view may fill itself once more.
    pub(super) fn older_retry_tick(&mut self, now: crate::time::Instant) {
        let view = &mut self.timeline;
        if let Some(at) = view.older_failed
            && !view.view_full
            && now.saturating_duration_since(at) >= older_retry_pause(view.older_failures)
        {
            view.older_failed = None;
            view.auto_fill_failed = false;
            self.dirty = true;
        }
    }

    /// What the dates beside the times and the day lines are laid out with.
    pub(crate) fn dates(&self) -> crate::dates::Dates {
        crate::dates::Dates {
            style: self.date_style,
            today: self.today,
        }
    }

    /// A new day on the clock: the dates and day lines are laid out again with it, so
    /// that yesterday's messages say so without a restart or a new message; and so does
    /// when they were read.
    fn date_tick(&mut self) {
        let today = self.date_clock.today();
        if today != self.today {
            self.today = today;
            self.tell_read_times();
            self.dirty = true;
        }
    }
}

/// Ticks come four times a second; one that comes this much later, by either clock,
/// follows a sleep of the machine or a stop of the app.
const CLOCK_JUMP: Duration = Duration::from_secs(30);
