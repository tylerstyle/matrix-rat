//! The page's sound (1.4): the rules around its one `<audio>` element (`audio_dom`), kept
//! pure so they are tested natively too.
//!
//! The engine decides what plays (`App`'s `AudioState`): it asks the page to get the
//! element ready inside the user's key or tap (`OsRequest::UnlockAudio`), hands it a
//! sound's bytes (`OsRequest::PlayAudio`) and what was sent on the sound's control channel
//! (`OsRequest::AudioControl`), or says that the sound readied for will not come
//! (`OsRequest::ReleaseAudio`). The element answers as a player in the terminal does, with
//! a [`PlayerUpdate`] for `App::on_audio`: what it has (`Controllable`), where it is
//! (`State`) and how it ended (`Ended`). [`Out`] holds which sound that is and words what
//! the element says; what it says is read off the element when its event comes, so an
//! event about the sound before (the element is shared) says nothing wrong.
//!
//! The lock screen (Media Session) is told only "Voice message" or "Audio", by
//! "matrix-rat": never the sender, the room or the file's name.

use std::time::Duration;

use matrix_rat_engine::engine::{
    AudioControl, AudioEnd, AudioFormat, AudioFormats, AudioReported, PlayerEvent, PlayerUpdate,
};

/// What the lock screen shows as the sound's artist.
pub const ARTIST: &str = "matrix-rat";

/// What the lock screen shows as the sound's title: never its sender, room or name.
pub fn title(voice: bool) -> &'static str {
    if voice { "Voice message" } else { "Audio" }
}

/// The kinds the browser plays: each [`AudioFormat`] asked of its `canPlayType`, which
/// answers `""` (or, in old browsers, `"no"`) for a kind it cannot play.
pub fn formats(can_play_type: impl Fn(&str) -> String) -> AudioFormats {
    AudioFormat::ALL
        .into_iter()
        .fold(AudioFormats::default(), |formats, format| {
            let answer = can_play_type(format.probe());
            let playable = !answer.is_empty() && !answer.eq_ignore_ascii_case("no");
            formats.with(format, playable)
        })
}

/// What the element says of itself when one of its events comes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Element {
    /// `currentTime`, in seconds.
    pub current: f64,
    /// `duration`: `NaN` before it is known, `Infinity` for a stream (a WebM recording
    /// often is one).
    pub duration: f64,
    pub paused: bool,
    /// `ended`: it played to its end (false again once another sound is loaded).
    pub ended: bool,
    /// `error` is set: the sound could not be loaded or played.
    pub failed: bool,
}

/// A number of seconds the element said, if it is a believable one.
fn seconds(value: f64) -> Option<Duration> {
    // A day at most: more is not a voice message, and `from_secs_f64` must not overflow.
    (value.is_finite() && (0.0..=86_400.0).contains(&value)).then(|| Duration::from_secs_f64(value))
}

/// Where the element is, as the app shows it.
pub fn reported(element: Element) -> AudioReported {
    AudioReported {
        position: seconds(element.current),
        paused: element.paused,
        length: seconds(element.duration).filter(|length| !length.is_zero()),
    }
}

/// Where a seek by `by` seconds goes: not before the start, nor past the end where the
/// end is known (there the element ends, as mpv does).
pub fn seek_target(current: f64, duration: f64, by: i32) -> f64 {
    let current = if current.is_finite() { current } else { 0.0 };
    let target = (current + f64::from(by)).max(0.0);
    if duration.is_finite() {
        target.min(duration.max(0.0))
    } else {
        target
    }
}

/// The lock screen's progress (`setPositionState`), which throws unless the length is
/// known and the position within it: `(duration, position)`.
pub fn position_state(element: Element) -> Option<(f64, f64)> {
    let duration = seconds(element.duration)?.as_secs_f64();
    if duration <= 0.0 {
        return None;
    }
    let position = if element.current.is_finite() {
        element.current.clamp(0.0, duration)
    } else {
        0.0
    };
    Some((duration, position))
}

/// How a refused `play()` ends the sound, by the `DOMException`'s name: the browser
/// would not let it start without a gesture (`NotAllowedError`), or could not play it.
/// `None` for `AbortError`: a pause or another sound came first, which is no end.
pub fn refused(name: &str) -> Option<AudioEnd> {
    match name {
        "AbortError" => None,
        "NotAllowedError" => Some(AudioEnd::Refused),
        _ => Some(AudioEnd::Failed),
    }
}

/// One of the element's events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// `loadedmetadata`: its length and kind are known, it can be moved in (if it is
    /// about the source the element has now: see [`Out::on_event`]).
    Loaded,
    /// `playing`, `pause`, `timeupdate`, `seeked`, `durationchange`: where it is.
    Moved,
    Ended,
    Error,
}

/// What the element is to do for a control of the app's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Play,
    Pause,
    /// To this many seconds.
    SeekTo(f64),
    /// Change `playbackRate` (keeping pitch).
    SetSpeed(f64),
    Stop,
}

/// The sound the element has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Track {
    id: u64,
    voice: bool,
    /// `Controllable` was said.
    controllable: bool,
}

/// Which of the app's sounds the element has, and what it says of it.
#[derive(Debug, Default)]
pub struct Out {
    current: Option<Track>,
    /// Counts each sound given to the element: a `play()` answered after another came
    /// is not about this one.
    generation: u64,
}

impl Out {
    /// The element is given sound `id`: what it says from now is about it. The
    /// generation its `play()` belongs to.
    pub fn play(&mut self, id: u64, voice: bool) -> u64 {
        self.generation += 1;
        self.current = Some(Track {
            id,
            voice,
            controllable: false,
        });
        self.generation
    }

    /// The sound it has, if any.
    pub fn current(&self) -> Option<u64> {
        self.current.map(|track| track.id)
    }

    /// Whether the sound it has is a voice message (for the lock screen's title).
    pub fn voice(&self) -> bool {
        self.current.is_some_and(|track| track.voice)
    }

    /// The generation of the sound the element has (a `play()` to go on with it).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether `generation` is still the sound the element has.
    pub fn is_current(&self, generation: u64) -> bool {
        self.current.is_some() && self.generation == generation
    }

    /// Whether the app's word that the sound readied for will not come
    /// (`OsRequest::ReleaseAudio`) lets the element go: only while it has none of the
    /// app's sounds (it holds the silent clip, or nothing). One that plays stays.
    pub fn may_let_go(&self) -> bool {
        self.current.is_none()
    }

    /// What the app hears of an event of the element's, given what the element says of
    /// itself then. Nothing while it has none of the app's sounds (it may be getting
    /// ready), and an end only when the element says so itself: an `ended` or `error`
    /// about a sound before it has none of that.
    pub fn on_event(&mut self, event: Event, element: Element) -> Vec<PlayerUpdate> {
        let Some(track) = self.current.as_mut() else {
            return Vec::new();
        };
        let id = track.id;
        let update = |event| PlayerUpdate { id, event };
        match event {
            Event::Ended if element.ended => self.end(AudioEnd::Finished).into_iter().collect(),
            Event::Error if element.failed => self.end(AudioEnd::Failed).into_iter().collect(),
            Event::Ended | Event::Error => Vec::new(),
            Event::Loaded | Event::Moved => {
                let mut updates = Vec::new();
                // Once its length is known it can be paused and moved in. Read off the
                // element, not taken from the event: a `loadedmetadata` of the source
                // before (the silent clip) comes while the new one's is not known.
                let ready = !element.duration.is_nan();
                if ready && !track.controllable {
                    track.controllable = true;
                    updates.push(update(PlayerEvent::Controllable));
                }
                updates.push(update(PlayerEvent::State(reported(element))));
                updates
            }
        }
    }

    /// The sound ends (it was stopped, or `play()` was refused): the app hears so once.
    pub fn end(&mut self, end: AudioEnd) -> Option<PlayerUpdate> {
        let track = self.current.take()?;
        Some(PlayerUpdate {
            id: track.id,
            event: PlayerEvent::Ended(end),
        })
    }

    /// What the element is to do for the app's `control` of sound `id`. A control of a
    /// sound it does not have (one that ended meanwhile) is nothing; the app says when a
    /// sound may be paused or moved (`Controllable`).
    pub fn control(&self, id: u64, control: AudioControl, element: Element) -> Option<Act> {
        if self.current() != Some(id) {
            return None;
        }
        Some(match control {
            AudioControl::TogglePause if element.paused => Act::Play,
            AudioControl::TogglePause => Act::Pause,
            AudioControl::Seek(by) => {
                Act::SeekTo(seek_target(element.current, element.duration, by))
            }
            AudioControl::SetSpeed(speed) => Act::SetSpeed(speed.factor()),
            AudioControl::Stop => Act::Stop,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(current: f64, duration: f64, paused: bool) -> Element {
        Element {
            current,
            duration,
            paused,
            ended: false,
            failed: false,
        }
    }

    fn state(id: u64, position: f64, length: Option<f64>, paused: bool) -> PlayerUpdate {
        PlayerUpdate {
            id,
            event: PlayerEvent::State(AudioReported {
                position: Some(Duration::from_secs_f64(position)),
                paused,
                length: length.map(Duration::from_secs_f64),
            }),
        }
    }

    #[test]
    fn the_browser_says_which_kinds_it_plays() {
        // As an iPhone before iOS 18.4: no Ogg at all.
        let formats = formats(|probe| {
            if probe.starts_with("audio/ogg") {
                String::new()
            } else if probe == "audio/flac" {
                "no".to_owned()
            } else {
                "maybe".to_owned()
            }
        });
        assert!(!formats.can(AudioFormat::OggOpus));
        assert!(!formats.can(AudioFormat::OggVorbis));
        assert!(!formats.can(AudioFormat::Flac));
        assert!(formats.can(AudioFormat::Mp4Aac));
        assert!(formats.can(AudioFormat::Mp3));
        assert!(formats.can(AudioFormat::WebmOpus));
        // Every kind is asked about, by its codec where the container says too little.
        let asked = std::cell::RefCell::new(Vec::new());
        formats_asked(&asked);
        assert_eq!(asked.borrow().len(), AudioFormat::ALL.len());
        assert!(
            asked
                .borrow()
                .contains(&"audio/ogg; codecs=opus".to_owned())
        );
    }

    fn formats_asked(asked: &std::cell::RefCell<Vec<String>>) {
        formats(|probe| {
            asked.borrow_mut().push(probe.to_owned());
            "probably".to_owned()
        });
    }

    #[test]
    fn the_lock_screen_names_no_one() {
        assert_eq!(title(true), "Voice message");
        assert_eq!(title(false), "Audio");
        assert_eq!(ARTIST, "matrix-rat");
    }

    #[test]
    fn the_element_says_where_it_is_once_it_has_the_sound() {
        let mut out = Out::default();
        // Getting ready (the silent clip of the unlock): nothing is said.
        assert!(
            out.on_event(Event::Moved, element(0.01, 0.02, false))
                .is_empty()
        );
        assert!(
            out.on_event(
                Event::Ended,
                Element {
                    ended: true,
                    ..element(0.02, 0.02, true)
                }
            )
            .is_empty()
        );

        out.play(3, true);
        assert_eq!(out.current(), Some(3));
        assert!(out.voice());
        // Before its length is known: where it is, not yet that it can be moved.
        assert_eq!(
            out.on_event(Event::Moved, element(0.0, f64::NAN, true)),
            [PlayerUpdate {
                id: 3,
                event: PlayerEvent::State(AudioReported {
                    position: Some(Duration::ZERO),
                    paused: true,
                    length: None,
                }),
            }]
        );
        assert_eq!(
            out.on_event(Event::Loaded, element(0.0, 4.0, true)),
            [
                PlayerUpdate {
                    id: 3,
                    event: PlayerEvent::Controllable,
                },
                state(3, 0.0, Some(4.0), true),
            ]
        );
        // Said once.
        assert_eq!(
            out.on_event(Event::Moved, element(1.5, 4.0, false)),
            [state(3, 1.5, Some(4.0), false)]
        );
        // A stream: no length.
        assert_eq!(
            out.on_event(Event::Moved, element(2.0, f64::INFINITY, false)),
            [state(3, 2.0, None, false)]
        );
    }

    #[test]
    fn a_loaded_event_of_the_source_before_does_not_make_it_controllable() {
        let mut out = Out::default();
        out.play(5, true);
        // The silent clip's `loadedmetadata`, run once the new source was set: the
        // element knows no length yet.
        assert_eq!(
            out.on_event(Event::Loaded, element(0.0, f64::NAN, true)),
            [PlayerUpdate {
                id: 5,
                event: PlayerEvent::State(AudioReported {
                    position: Some(Duration::ZERO),
                    paused: true,
                    length: None,
                }),
            }]
        );
        // Its own, with the length known: now.
        assert_eq!(
            out.on_event(Event::Loaded, element(0.0, 7.0, true))[0],
            PlayerUpdate {
                id: 5,
                event: PlayerEvent::Controllable,
            }
        );
        // A stream's length is known as infinite: it can be paused too.
        let mut out = Out::default();
        out.play(6, true);
        assert_eq!(
            out.on_event(Event::Loaded, element(0.0, f64::INFINITY, true))[0],
            PlayerUpdate {
                id: 6,
                event: PlayerEvent::Controllable,
            }
        );
    }

    #[test]
    fn the_element_is_let_go_only_while_it_has_none_of_the_apps_sounds() {
        let mut out = Out::default();
        // Readied (the silent clip) or empty: a sound that does not come lets it go.
        assert!(out.may_let_go());
        out.play(1, false);
        assert!(!out.may_let_go(), "a sound that plays stays");
        out.end(AudioEnd::Stopped);
        assert!(out.may_let_go());
        out.play(2, true);
        out.on_event(
            Event::Ended,
            Element {
                ended: true,
                ..element(3.0, 3.0, true)
            },
        );
        assert!(out.may_let_go());
    }

    #[test]
    fn it_ends_once_and_only_when_the_element_says_so() {
        let mut out = Out::default();
        out.play(1, false);
        // An `ended` or `error` of the sound before: the element does not say so now.
        assert!(
            out.on_event(Event::Ended, element(0.0, 4.0, false))
                .is_empty()
        );
        assert!(
            out.on_event(Event::Error, element(0.0, 4.0, false))
                .is_empty()
        );
        let ended = Element {
            ended: true,
            ..element(4.0, 4.0, true)
        };
        assert_eq!(
            out.on_event(Event::Ended, ended),
            [PlayerUpdate {
                id: 1,
                event: PlayerEvent::Ended(AudioEnd::Finished),
            }]
        );
        assert_eq!(out.current(), None);
        assert!(out.on_event(Event::Ended, ended).is_empty());

        let generation = out.play(2, true);
        assert!(out.is_current(generation));
        let failed = Element {
            failed: true,
            ..element(0.0, f64::NAN, true)
        };
        assert_eq!(
            out.on_event(Event::Error, failed),
            [PlayerUpdate {
                id: 2,
                event: PlayerEvent::Ended(AudioEnd::Failed),
            }]
        );
        assert!(!out.is_current(generation));

        // Stopped (or refused): said once.
        let generation = out.play(3, true);
        let next = out.play(4, true);
        assert!(!out.is_current(generation), "another sound came");
        assert!(out.is_current(next));
        assert_eq!(
            out.end(AudioEnd::Stopped),
            Some(PlayerUpdate {
                id: 4,
                event: PlayerEvent::Ended(AudioEnd::Stopped),
            })
        );
        assert_eq!(out.end(AudioEnd::Stopped), None);
    }

    #[test]
    fn the_apps_controls_become_the_elements_acts() {
        let mut out = Out::default();
        let at = element(3.0, 10.0, false);
        // No sound: nothing to do.
        assert_eq!(out.control(1, AudioControl::Stop, at), None);
        out.play(1, true);
        assert_eq!(
            out.control(1, AudioControl::TogglePause, at),
            Some(Act::Pause)
        );
        assert_eq!(
            out.control(1, AudioControl::TogglePause, element(3.0, 10.0, true)),
            Some(Act::Play)
        );
        assert_eq!(
            out.control(1, AudioControl::Seek(-5), at),
            Some(Act::SeekTo(0.0))
        );
        assert_eq!(
            out.control(1, AudioControl::Seek(5), at),
            Some(Act::SeekTo(8.0))
        );
        assert_eq!(
            out.control(1, AudioControl::Seek(5), element(8.0, 10.0, false)),
            Some(Act::SeekTo(10.0))
        );
        assert_eq!(
            out.control(
                1,
                AudioControl::SetSpeed(matrix_rat_engine::engine::PlaybackSpeed::X1_5),
                at
            ),
            Some(Act::SetSpeed(1.5))
        );
        assert_eq!(out.control(1, AudioControl::Stop, at), Some(Act::Stop));
        // A sound it no longer has.
        assert_eq!(out.control(7, AudioControl::Stop, at), None);
    }

    #[test]
    fn seeking_and_the_lock_screens_progress_stay_within_the_sound() {
        assert_eq!(seek_target(2.0, f64::NAN, 5), 7.0);
        assert_eq!(seek_target(2.0, f64::INFINITY, -5), 0.0);
        assert_eq!(seek_target(f64::NAN, 4.0, 5), 4.0);
        assert_eq!(position_state(element(1.0, 4.0, false)), Some((4.0, 1.0)));
        assert_eq!(position_state(element(5.0, 4.0, false)), Some((4.0, 4.0)));
        assert_eq!(position_state(element(1.0, f64::NAN, false)), None);
        assert_eq!(position_state(element(1.0, f64::INFINITY, false)), None);
        assert_eq!(position_state(element(0.0, 0.0, false)), None);
        assert_eq!(reported(element(-1.0, 1e300, false)).position, None);
        assert_eq!(reported(element(1.0, 1e300, false)).length, None);
    }

    #[test]
    fn a_refused_start_says_why() {
        assert_eq!(refused("NotAllowedError"), Some(AudioEnd::Refused));
        assert_eq!(refused("NotSupportedError"), Some(AudioEnd::Failed));
        assert_eq!(refused("AbortError"), None);
    }
}
