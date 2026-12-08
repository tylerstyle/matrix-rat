//! Pure rules of the browser's `<video>` overlay, tested natively.
//!
//! Separate from [`crate::audio`]: `<audio>` stays detached, survives scroll/screen-lock,
//! and reports second-by-second timeline progress back into the TUI, whereas `<video>`
//! owns a modal overlay over the chat with native browser controls, pauses when the tab is
//! hidden, catches audio-only `0x0` black-box decodes, and stays open on natural `ended`
//! so the user can replay or scrub.

use matrix_rat_engine::engine::{VideoEvent, VideoFormat, VideoFormats, VideoUpdate};

/// Lock screen / Media Session metadata: never sender, room, or file name.
pub const TITLE: &str = "Video";
pub const ARTIST: &str = "matrix-rat";

/// `HTMLMediaElement.HAVE_CURRENT_DATA` (at least one frame available).
pub const HAVE_CURRENT_DATA: u16 = 2;

/// Asks `can_play` (`video.canPlayType`) once for each [`VideoFormat`]. Any non-empty
/// reply (`"probably"` or `"maybe"`) counts as playable.
pub fn formats(mut can_play: impl FnMut(&str) -> String) -> VideoFormats {
    let mut supported = VideoFormats::default();
    for format in VideoFormat::ALL {
        if !can_play(format.probe()).is_empty() {
            supported = supported.with(format, true);
        }
    }
    supported
}

/// Snapshot of the `<video>` element's relevant DOM properties.
#[derive(Debug, Clone, Copy, Default)]
pub struct Element {
    pub ready_state: u16,
    pub video_width: u32,
    pub video_height: u32,
    pub current: f64,
    pub duration: f64,
    pub paused: bool,
    pub ended: bool,
    pub failed: bool,
}

/// DOM media events watched on `#video-player`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    LoadedData,
    Playing,
    Pause,
    TimeUpdate,
    Ended,
    Error,
}

/// Translates the DOM `error.name` from a rejected `video.play()` promise.
///
/// - `AbortError`: superseded by a new source, `pause()`, or close — ignored.
/// - `NotAllowedError`: autoplay policy blocked playback — keep native controls visible so
///   the user can tap Play directly without re-downloading.
/// - Anything else (e.g. `NotSupportedError`): unplayable codec/container.
pub fn refused(error_name: &str) -> Option<VideoEvent> {
    match error_name {
        "AbortError" => None,
        "NotAllowedError" => Some(VideoEvent::Refused),
        _ => Some(VideoEvent::Unsupported),
    }
}

/// How `keydown` should handle a key while the video overlay is topmost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRoute {
    /// Leave the event to the browser's `<video controls>` or focused overlay button.
    Native,
    /// Move focus cyclically among the overlay's visible controls (`Tab` / `Shift+Tab`).
    TrapTab,
    /// Consume with `preventDefault()` so keys like `Space`/arrows do not scroll an
    /// ancestor when focus rests on the bare `#video-overlay` container instead of a control.
    Swallow,
    /// Do not `preventDefault`: let the browser leave element fullscreen first.
    ExitFullscreen,
    /// Hand to the engine (which binds `Esc`, `q`, `s`, `F1`, `?`, `Ctrl-P`, …).
    Engine,
}

/// Pure routing rule for `keydown` while `video_interactive()` is true.
///
/// `on_control` is true when the event's target is an interactive control inside the
/// overlay (`#video-player`, `#video-close`, or `#video-download`), as opposed to the
/// bare `#video-overlay` container or a non-control label.
pub fn route_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    meta: bool,
    on_control: bool,
    fullscreen: bool,
) -> KeyRoute {
    let plain = !ctrl && !alt && !meta;
    if plain && key == "Escape" {
        return if fullscreen {
            KeyRoute::ExitFullscreen
        } else {
            KeyRoute::Engine
        };
    }
    if plain && key == "Tab" {
        return KeyRoute::TrapTab;
    }
    if plain && matches!(key, "q" | "s" | "F1" | "?") {
        return KeyRoute::Engine;
    }
    if on_control && plain {
        return KeyRoute::Native;
    }
    if plain
        && matches!(
            key,
            " " | "ArrowUp"
                | "ArrowDown"
                | "ArrowLeft"
                | "ArrowRight"
                | "PageUp"
                | "PageDown"
                | "Home"
                | "End"
        )
    {
        return KeyRoute::Swallow;
    }
    KeyRoute::Engine
}

/// Picks the next focused index inside a modal `Tab` / `Shift+Tab` focus ring of length `len`.
pub fn trap_tab_index(current: Option<usize>, len: usize, shift: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, shift) {
        (Some(i), false) => (i + 1) % len,
        (Some(i), true) if i == 0 || i >= len => len - 1,
        (Some(i), true) => i - 1,
        (None, false) => 0,
        (None, true) => len - 1,
    })
}

/// Media Session `playbackState` string (`"playing"` or `"paused"`).
pub fn playback_state(element: Element) -> &'static str {
    if element.paused || element.ended {
        "paused"
    } else {
        "playing"
    }
}

/// Valid `(duration, position)` pair for `navigator.mediaSession.setPositionState`.
pub fn position_state(element: Element) -> Option<(f64, f64)> {
    let duration = element.duration;
    let current = element.current;
    if !duration.is_finite() || duration <= 0.0 || !current.is_finite() || current < 0.0 {
        return None;
    }
    Some((duration, current.min(duration)))
}

/// Outcome of handling a media event or rejected `play()` promise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reaction {
    pub update: Option<VideoUpdate>,
    /// True when the DOM shell must immediately pause, clear `src`, and revoke its `Blob`
    /// URL (so an unplayable or audio-only `0x0` clip never sits as a black box).
    pub unload: bool,
}

impl Reaction {
    const NONE: Self = Self {
        update: None,
        unload: false,
    };
}

/// Pure generation-guarded state machine for `#video-player`.
#[derive(Debug, Default)]
pub struct Out {
    generation: u64,
    current: Option<u64>,
    shown: bool,
    refused: bool,
}

impl Out {
    /// Readies the element with the silent unlock clip; ignores any earlier load.
    pub fn unlock(&mut self) {
        self.generation += 1;
        self.current = None;
        self.shown = false;
        self.refused = false;
    }

    /// Starts loading video `id`; returns its generation tag for the async `play()` check.
    pub fn play(&mut self, id: u64) -> u64 {
        self.generation += 1;
        self.current = Some(id);
        self.shown = false;
        self.refused = false;
        self.generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn current(&self) -> Option<u64> {
        self.current
    }

    pub fn is_active(&self) -> bool {
        self.current.is_some()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.current.is_some() && self.generation == generation
    }

    /// Whether `OsRequest::ReleaseVideo` may unload the silent clip (only when no real
    /// video is currently active).
    pub fn may_let_go(&self) -> bool {
        self.current.is_none()
    }

    /// Clears the current video and bumps the generation so stale promises/events drop.
    pub fn clear(&mut self) {
        self.generation += 1;
        self.current = None;
        self.shown = false;
        self.refused = false;
    }

    /// Processes a rejected `video.play()` promise tagged with `generation`.
    pub fn on_refused(&mut self, generation: u64, error_name: &str) -> Reaction {
        if !self.is_current(generation) {
            return Reaction::NONE;
        }
        let Some(id) = self.current else {
            return Reaction::NONE;
        };
        let Some(event) = refused(error_name) else {
            return Reaction::NONE;
        };
        match event {
            VideoEvent::Refused => {
                self.refused = true;
                Reaction {
                    update: Some(VideoUpdate { id, event }),
                    unload: false,
                }
            }
            VideoEvent::Unsupported => {
                self.clear();
                Reaction {
                    update: Some(VideoUpdate { id, event }),
                    unload: true,
                }
            }
            VideoEvent::Ready | VideoEvent::Closed => Reaction {
                update: Some(VideoUpdate { id, event }),
                unload: false,
            },
        }
    }

    /// Processes a DOM media event from `#video-player`.
    pub fn on_event(&mut self, event: Event, element: Element) -> Reaction {
        let Some(id) = self.current else {
            return Reaction::NONE;
        };
        if event == Event::Error || element.failed {
            self.clear();
            return Reaction {
                update: Some(VideoUpdate {
                    id,
                    event: VideoEvent::Unsupported,
                }),
                unload: true,
            };
        }
        match event {
            Event::LoadedData | Event::Playing => {
                if element.ready_state >= HAVE_CURRENT_DATA
                    && (element.video_width == 0 || element.video_height == 0)
                {
                    // Audio-only decode (e.g. unsupported HEVC video track with AAC audio):
                    // never leave a silent or sound-only black box on screen.
                    self.clear();
                    return Reaction {
                        update: Some(VideoUpdate {
                            id,
                            event: VideoEvent::Unsupported,
                        }),
                        unload: true,
                    };
                }
                if element.video_width > 0 && element.video_height > 0 {
                    let promote = (!self.shown && !self.refused)
                        || (self.refused && event == Event::Playing && !element.paused);
                    if promote {
                        self.shown = true;
                        self.refused = false;
                        return Reaction {
                            update: Some(VideoUpdate {
                                id,
                                event: VideoEvent::Ready,
                            }),
                            unload: false,
                        };
                    }
                }
                Reaction::NONE
            }
            // Keep the last frame and native controls open on natural `ended` so the user
            // can replay or scrub until they close the overlay.
            Event::Pause | Event::TimeUpdate | Event::Ended => Reaction::NONE,
            Event::Error => unreachable!("handled above"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good_frame(paused: bool) -> Element {
        Element {
            ready_state: HAVE_CURRENT_DATA,
            video_width: 640,
            video_height: 360,
            current: 0.25,
            duration: 5.0,
            paused,
            ended: false,
            failed: false,
        }
    }

    #[test]
    fn formats_maps_non_empty_can_play_type() {
        let f = formats(|probe| {
            if probe == "video/mp4" {
                "probably".into()
            } else if probe == "video/webm" {
                "maybe".into()
            } else {
                String::new()
            }
        });
        assert!(f.can(VideoFormat::Mp4));
        assert!(f.can(VideoFormat::Webm));
        assert!(!f.can(VideoFormat::Mp4Hevc));
        assert!(!f.can(VideoFormat::Avi));
    }

    #[test]
    fn ready_emits_once_and_ended_keeps_video_open() {
        let mut out = Out::default();
        assert!(out.may_let_go());
        out.unlock();
        assert!(out.may_let_go());

        let gen1 = out.play(10);
        assert!(!out.may_let_go());
        assert!(out.is_current(gen1));

        let r = out.on_event(Event::LoadedData, good_frame(false));
        assert_eq!(
            r,
            Reaction {
                update: Some(VideoUpdate {
                    id: 10,
                    event: VideoEvent::Ready
                }),
                unload: false,
            }
        );
        // Subsequent playing/timeupdate/pause/ended do not spam Ready or unload.
        assert_eq!(
            out.on_event(Event::Playing, good_frame(false)),
            Reaction::NONE
        );
        assert_eq!(
            out.on_event(Event::TimeUpdate, good_frame(false)),
            Reaction::NONE
        );
        let ended = Element {
            paused: true,
            ended: true,
            ..good_frame(true)
        };
        assert_eq!(out.on_event(Event::Ended, ended), Reaction::NONE);
        assert!(out.is_active());
        assert_eq!(playback_state(ended), "paused");
    }

    #[test]
    fn zero_by_zero_decode_and_media_error_unload_as_unsupported() {
        let mut out = Out::default();
        out.play(3);
        let audio_only = Element {
            ready_state: HAVE_CURRENT_DATA,
            video_width: 0,
            video_height: 0,
            current: 0.0,
            duration: 10.0,
            paused: false,
            ended: false,
            failed: false,
        };
        let r = out.on_event(Event::LoadedData, audio_only);
        assert_eq!(
            r,
            Reaction {
                update: Some(VideoUpdate {
                    id: 3,
                    event: VideoEvent::Unsupported
                }),
                unload: true,
            }
        );
        assert!(!out.is_active());

        out.play(4);
        let r = out.on_event(Event::Error, Element::default());
        assert_eq!(
            r,
            Reaction {
                update: Some(VideoUpdate {
                    id: 4,
                    event: VideoEvent::Unsupported
                }),
                unload: true,
            }
        );
        assert!(!out.is_active());
    }

    #[test]
    fn refused_autoplay_keeps_controls_until_user_plays_and_drops_stale_generations() {
        let mut out = Out::default();
        let g1 = out.play(1);
        assert_eq!(out.on_refused(g1, "AbortError"), Reaction::NONE);

        let r = out.on_refused(g1, "NotAllowedError");
        assert_eq!(
            r,
            Reaction {
                update: Some(VideoUpdate {
                    id: 1,
                    event: VideoEvent::Refused
                }),
                unload: false,
            }
        );
        assert!(out.is_active());
        // First decoded frame while still paused stays in TapToPlay.
        assert_eq!(
            out.on_event(Event::LoadedData, good_frame(true)),
            Reaction::NONE
        );
        // Once the user taps Play, Playing promotes back to Ready.
        let r = out.on_event(Event::Playing, good_frame(false));
        assert_eq!(
            r.update,
            Some(VideoUpdate {
                id: 1,
                event: VideoEvent::Ready
            })
        );

        // Replacing with video 2 invalidates generation 1.
        let g2 = out.play(2);
        assert_ne!(g1, g2);
        assert_eq!(out.on_refused(g1, "NotSupportedError"), Reaction::NONE);
        let r = out.on_refused(g2, "NotSupportedError");
        assert_eq!(
            r,
            Reaction {
                update: Some(VideoUpdate {
                    id: 2,
                    event: VideoEvent::Unsupported
                }),
                unload: true,
            }
        );
    }

    #[test]
    fn key_routing_preserves_native_controls_traps_tab_and_swallows_bare_scroll() {
        assert_eq!(
            route_key("Escape", false, false, false, true, true),
            KeyRoute::ExitFullscreen
        );
        assert_eq!(
            route_key("Escape", false, false, false, true, false),
            KeyRoute::Engine
        );
        assert_eq!(
            route_key("Tab", false, false, false, true, false),
            KeyRoute::TrapTab
        );
        assert_eq!(
            route_key("Tab", false, false, false, false, false),
            KeyRoute::TrapTab
        );
        for native_key in [" ", "Enter", "ArrowLeft", "ArrowRight", "f", "m", "0"] {
            assert_eq!(
                route_key(native_key, false, false, false, true, false),
                KeyRoute::Native,
                "{native_key}"
            );
        }
        // On the bare container (`on_control == false`), scrolling keys are swallowed so
        // they cannot scroll an ancestor behind the modal dialog.
        for scroll_key in [
            " ",
            "ArrowUp",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
            "PageDown",
        ] {
            assert_eq!(
                route_key(scroll_key, false, false, false, false, false),
                KeyRoute::Swallow,
                "{scroll_key}"
            );
        }
        for app_key in ["q", "s", "F1", "?"] {
            assert_eq!(
                route_key(app_key, false, false, false, true, false),
                KeyRoute::Engine,
                "{app_key}"
            );
        }
        assert_eq!(
            route_key("p", true, false, false, true, false),
            KeyRoute::Engine
        );
    }

    #[test]
    fn trap_tab_index_cycles_forward_and_backward() {
        assert_eq!(trap_tab_index(None, 0, false), None);
        assert_eq!(trap_tab_index(Some(0), 0, true), None);
        assert_eq!(trap_tab_index(None, 3, false), Some(0));
        assert_eq!(trap_tab_index(None, 3, true), Some(2));
        assert_eq!(trap_tab_index(Some(0), 3, false), Some(1));
        assert_eq!(trap_tab_index(Some(1), 3, false), Some(2));
        assert_eq!(trap_tab_index(Some(2), 3, false), Some(0));
        assert_eq!(trap_tab_index(Some(0), 3, true), Some(2));
        assert_eq!(trap_tab_index(Some(2), 3, true), Some(1));
        assert_eq!(trap_tab_index(Some(5), 3, true), Some(2));
        assert_eq!(trap_tab_index(Some(0), 1, false), Some(0));
        assert_eq!(trap_tab_index(Some(0), 1, true), Some(0));
    }

    #[test]
    fn position_state_bounds_and_generic_metadata() {
        assert_eq!(TITLE, "Video");
        assert_eq!(ARTIST, "matrix-rat");
        assert_eq!(position_state(Element::default()), None);
        assert_eq!(
            position_state(Element {
                current: 12.0,
                duration: 10.0,
                ..Default::default()
            }),
            Some((10.0, 10.0))
        );
        assert_eq!(
            position_state(Element {
                current: f64::NAN,
                duration: 10.0,
                ..Default::default()
            }),
            None
        );
    }
}
