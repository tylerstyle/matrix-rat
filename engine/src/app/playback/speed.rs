//! How fast sounds play: the steps, which players can change it and when, and the reason where
//! none can, or where no sound can be played at all.

use crate::app::App;
use crate::audio::{Control, NoPlayer, PlaybackSpeed, Player, SpeedSupport};

impl App {
    /// Whether playback speed can be changed here, and how it applies.
    pub(crate) fn audio_speed_support(&self) -> SpeedSupport {
        if self.audio.browser.is_some() {
            SpeedSupport::Live
        } else if self.platform.is_browser() || self.audio.ssh {
            SpeedSupport::Unsupported
        } else {
            self.audio
                .player
                .as_ref()
                .map_or(SpeedSupport::Unsupported, Player::speed_support)
        }
    }

    /// Why no sound can be played here (the demo, which has no account to fetch one with, aside),
    /// or `None` where one can.
    pub(crate) fn audio_play_refused(&self) -> Option<&'static str> {
        if self.audio.browser.is_some() {
            return None;
        }
        if self.platform.is_browser() {
            return Some("browser cannot play audio");
        }
        if self.audio.ssh {
            return Some("not over SSH");
        }
        match &self.audio.player {
            Ok(_) => None,
            Err(NoPlayer::NoneFound) => Some("no audio player found"),
            Err(NoPlayer::BadCommand) => Some("audio player setting invalid"),
            Err(NoPlayer::Missing) => Some("audio player not found"),
        }
    }

    /// Why playback speed is unavailable here (for greying in the palette, Settings,
    /// context menu and toasts), or `None` when supported (`mpv`, `ffplay`, or browser).
    pub(crate) fn audio_speed_refused(&self) -> Option<&'static str> {
        self.audio_play_refused()
            .or(match self.audio_speed_support() {
                SpeedSupport::Live | SpeedSupport::NextPlay => None,
                SpeedSupport::Unsupported => Some("needs mpv or ffplay"),
            })
    }

    /// Playback speed shown as a clickable pill on the audio bar (`None` when the
    /// configured player does not support speed). While playing on a non-live player
    /// (e.g. `ffplay`, or native `mpv` whose control socket has not connected), shows
    /// the speed that is actually playing (`started_speed`) rather than the next-play
    /// setting.
    pub(crate) fn audio_bar_speed(&self) -> Option<PlaybackSpeed> {
        if self.audio_speed_refused().is_some() {
            return None;
        }
        if let Some(playing) = self.audio.playing() {
            let live_now = self.audio.browser.is_some()
                || (self.audio_speed_support() == SpeedSupport::Live && playing.controllable);
            if !live_now {
                return Some(playing.started_speed);
            }
        }
        Some(self.audio.speed)
    }

    /// Steps playback speed (`1` cycles `1× → 1.25× → 1.5× → 2× → 1×`, `-1` for Settings
    /// `←`), persists it as `audio_speed`, and applies it immediately to `mpv` / browser.
    pub(in crate::app) fn step_audio_speed(&mut self, delta: isize) {
        if let Some(why) = self.audio_speed_refused() {
            self.show_toast(format!("Playback speed: {why}"));
            return;
        }
        let next = self.audio.speed.step(delta);
        self.audio.speed = next;
        self.save_setting("audio_speed", next.name());
        self.dirty = true;
        let support = self.audio_speed_support();
        let playing = self.audio.playing();
        let is_playing = playing.is_some();
        let is_controllable = playing.is_some_and(|p| p.controllable);
        if support == SpeedSupport::Live
            && let Some(playing) = playing
        {
            let _ = playing.control.send(Control::SetSpeed(next));
            self.drain_audio_controls();
        }
        if matches!(self.modal, Some(crate::modal::Modal::Settings(_))) {
            return;
        }
        let pill_visible = self
            .hits
            .rect_of(crate::ui::hit::HitId::AudioSpeed)
            .is_some();
        match (support, is_playing) {
            (SpeedSupport::NextPlay, true) => {
                self.show_toast(format!(
                    "Playback speed: {} (from the next play with ffplay)",
                    next.label()
                ));
            }
            (SpeedSupport::Live, true) if self.audio.browser.is_none() && !is_controllable => {
                self.show_toast(format!(
                    "Playback speed: {} (from the next play)",
                    next.label()
                ));
            }
            // When the speed pill was drawn on the last frame (browser bottom bar or
            // visible inline row), it already updates in place — skipping the toast keeps
            // the bottom bar's pill clickable for consecutive taps in the browser.
            (SpeedSupport::Live, true) if pill_visible => {}
            _ => {
                self.show_toast(format!("Playback speed: {}", next.label()));
            }
        }
    }
}

#[cfg(test)]
mod tests;
