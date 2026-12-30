use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::Action;
use crate::app::playback::tests::{
    Dir, app_with, asked, browser_with, bytes_arrive, key, opus, page_asked, select, stop, text,
    toast, unlock, update, voice,
};
use crate::app::playback::{AudioView, Phase, PlaybackBar, Sound};
use crate::app::{App, OsRequest};
use crate::audio::{Control, End, Format, Formats, PlaybackSpeed, PlayerEvent, Reported};
use crate::input::KeyCode;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{AudioMeta, MediaKind, Message};

/// The sounds asked of the worker, and where each was to go.
fn fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, Option<PathBuf>)> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::FetchAudio { id, dir, .. } = command {
            seen.push((id, dir));
        }
    }
    seen
}

/// An audio message (not a voice message) `id` of the stated type.
fn audio_of(id: &str, mime: Option<&str>) -> Message {
    let mut message = voice(id, false);
    let file = message.file.as_mut().unwrap();
    file.kind = MediaKind::Audio;
    file.audio = Some(Arc::new(AudioMeta {
        mime: mime.map(str::to_owned),
        ..AudioMeta::clone(file.audio.as_deref().unwrap())
    }));
    message
}

#[test]
fn in_the_browser_the_tap_readies_the_page_and_the_bytes_play_there() {
    let (mut app, mut commands) =
        browser_with(vec![text("t", "hi"), voice("v1", true)], Formats::ALL);
    select(&mut app, 1);
    let caps = app.audio_caps();
    assert!(caps.can_play, "{caps:?}");
    app.on_event(key(KeyCode::Char('x')));
    // Inside the key's gesture the page readies its element; the bytes are fetched
    // without a folder.
    assert_eq!(page_asked(&mut app), [unlock(true)]);
    assert_eq!(fetches(&mut commands), [(1, None)]);
    assert!(app.audio_loading());

    bytes_arrive(&mut app, 1, opus());
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::PlayAudio {
            id: 1,
            bytes: opus(),
            mime: "audio/ogg",
            voice: true,
            speed: PlaybackSpeed::X1,
        }]
    );
    assert!(app.take_audio_start().is_none(), "no player is started");
    let room = app.rooms[0].clone();
    assert!(matches!(
        app.audio_in(&room),
        Some((1, AudioView::Playing { .. }))
    ));
    // Before the element answers, Space does nothing and says nothing.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(page_asked(&mut app).is_empty());
    assert!(app.toast.is_none());

    // The element has it: pause and the seek keys go to the page.
    update(&mut app, 1, PlayerEvent::Controllable);
    assert!(app.audio_caps().can_pause);
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Right));
    let control = |control| OsRequest::AudioControl { id: 1, control };
    assert_eq!(
        page_asked(&mut app),
        [
            control(Control::TogglePause),
            control(Control::Seek(-5)),
            control(Control::Seek(5)),
        ]
    );
    // What the element says is what is shown.
    let secs = Duration::from_secs;
    update(
        &mut app,
        1,
        PlayerEvent::State(Reported {
            position: Some(secs(3)),
            paused: true,
            length: Some(secs(4)),
        }),
    );
    assert_eq!(
        app.audio_in(&room),
        Some((
            1,
            AudioView::Playing {
                position: secs(3),
                length: Some(secs(4)),
                paused: true,
            }
        ))
    );
    assert!(app.audio_caps().paused);

    // `x` again stops it in the page; the element's last word changes nothing.
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(page_asked(&mut app), [stop(1)]);
    assert!(!app.audio_caps().active);
    update(&mut app, 1, PlayerEvent::Ended(End::Stopped));
    assert!(app.toast.is_none());
    assert!(page_asked(&mut app).is_empty());
    assert!(fetches(&mut commands).is_empty());
}

#[test]
fn in_the_browser_a_kind_it_cannot_play_is_not_fetched_and_says_why() {
    let no_opus = Formats::ALL.with(Format::OggOpus, false);
    let (mut app, mut commands) = browser_with(
        vec![
            voice("v1", true),
            audio_of("unstated", None),
            audio_of("song", Some("audio/mpeg")),
            audio_of("odd", Some("audio/x-odd")),
        ],
        no_opus,
    );
    let said = "This browser can't play Ogg/Opus; use Download original";
    // Said to be Ogg/Opus: not even fetched.
    select(&mut app, 0);
    assert!(app.audio_caps().can_play, "a tap says why");
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(toast(&app), said);
    assert!(page_asked(&mut app).is_empty());
    assert!(fetches(&mut commands).is_empty());
    assert!(!app.audio_caps().active);

    // Of no stated type: fetched, and its bytes show what it is.
    app.toast = None;
    select(&mut app, 1);
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(page_asked(&mut app), [unlock(false)]);
    assert_eq!(fetches(&mut commands), [(1, None)]);
    bytes_arrive(&mut app, 1, opus());
    assert_eq!(toast(&app), said);
    // The element readied for it lets go again.
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert!(!app.audio_caps().active);

    // What it plays plays, as the type its bytes show.
    app.toast = None;
    select(&mut app, 2);
    app.perform(Action::PlayAudio);
    page_asked(&mut app);
    bytes_arrive(&mut app, 2, b"ID3\x04 an mp3".to_vec());
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::PlayAudio {
            id: 2,
            bytes: b"ID3\x04 an mp3".to_vec(),
            mime: "audio/mpeg",
            voice: false,
            speed: PlaybackSpeed::X1,
        }]
    );
    assert!(app.toast.is_none());

    // A type of no known kind, and bytes that show none: the page is left to look.
    select(&mut app, 3);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [stop(2), unlock(false)]);
    bytes_arrive(&mut app, 3, b"something".to_vec());
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::PlayAudio {
            id: 3,
            bytes: b"something".to_vec(),
            mime: "",
            voice: false,
            speed: PlaybackSpeed::X1,
        }]
    );
}

#[test]
fn in_the_browser_the_first_sounds_stop_comes_before_the_next_ones_start() {
    let (mut app, _commands) =
        browser_with(vec![voice("v1", true), voice("v2", false)], Formats::ALL);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    bytes_arrive(&mut app, 1, opus());
    assert_eq!(page_asked(&mut app).len(), 2);
    select(&mut app, 1);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [stop(1), unlock(true)]);
    // A late answer for the first is dropped.
    bytes_arrive(&mut app, 1, opus());
    assert!(page_asked(&mut app).is_empty());
    bytes_arrive(&mut app, 2, opus());
    assert!(matches!(
        page_asked(&mut app).as_slice(),
        [OsRequest::PlayAudio { id: 2, .. }]
    ));
    // News of the first is not about the second.
    update(&mut app, 1, PlayerEvent::Ended(End::Failed));
    assert!(app.toast.is_none());
    assert!(app.audio_caps().active);

    // What is sent on the sound's channel (as the browser's status bar does)
    // reaches the page too.
    let Some(Sound {
        phase: Phase::Playing(playing),
        ..
    }) = &app.audio.current
    else {
        panic!("not playing");
    };
    playing.control.send(Control::TogglePause).unwrap();
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::AudioControl {
            id: 2,
            control: Control::TogglePause,
        }]
    );
}

#[test]
fn in_the_browser_endings_say_why_and_logging_out_stops_it() {
    let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
    fn play(app: &mut App) -> u64 {
        select(app, 0);
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        bytes_arrive(app, id, opus());
        page_asked(app);
        id
    }
    let id = play(&mut app);
    update(&mut app, id, PlayerEvent::Ended(End::Finished));
    assert!(!app.audio_caps().active);
    assert!(app.toast.is_none());

    let id = play(&mut app);
    update(&mut app, id, PlayerEvent::Ended(End::Failed));
    assert!(!app.audio_caps().active);
    assert_eq!(
        toast(&app),
        "This browser could not play this file; use Download original"
    );

    let id = play(&mut app);
    update(&mut app, id, PlayerEvent::Ended(End::Refused));
    assert_eq!(
        toast(&app),
        "The browser did not let the sound start: try again"
    );

    // Logging out: the page stops it.
    let id = play(&mut app);
    app.reset_session();
    assert_eq!(page_asked(&mut app), [stop(id)]);
    assert!(!app.audio_caps().active);
}

/// The page may not have had its turn since it was last asked for something: it stops the
/// session's sound, and begins none of it.
#[test]
fn in_the_browser_a_session_that_ends_leaves_no_sound_to_play() {
    type Asked = fn(&mut App);
    let tapped: Asked = |_| {};
    let come: Asked = |app| {
        assert_eq!(page_asked(app), [unlock(true)]);
        bytes_arrive(app, 1, opus());
    };
    let plays: Asked = |app| {
        bytes_arrive(app, 1, opus());
        page_asked(app);
        update(app, 1, PlayerEvent::Controllable);
        app.on_event(key(KeyCode::Char(' ')));
    };
    let let_go = OsRequest::ReleaseAudio;
    for (asked, then) in [
        (tapped, vec![let_go.clone()]),
        // The element was readied for it and plays nothing that could be stopped.
        (come, vec![let_go, stop(1)]),
        (plays, vec![stop(1)]),
    ] {
        let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        asked(&mut app);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(page_asked(&mut app), then);
    }
}

#[test]
fn in_the_browser_a_sound_that_does_not_come_lets_the_element_go() {
    let no_opus = Formats::ALL.with(Format::OggOpus, false);
    let (mut app, mut commands) = browser_with(
        vec![
            voice("v1", true),
            voice("v2", false),
            audio_of("unstated", None),
        ],
        Formats::ALL,
    );
    let canceled = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        asked(commands).iter().any(|asked| asked == "CancelAudio")
    };
    // Given up while it loads: `x` again, and `Esc`.
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [unlock(true)]);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert!(canceled(&mut commands));
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [unlock(true)]);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert!(canceled(&mut commands));
    assert!(!app.audio_caps().active);

    // Replaced while it loads: the element lets go before it is readied again.
    app.perform(Action::PlayAudio);
    page_asked(&mut app);
    select(&mut app, 1);
    app.perform(Action::PlayAudio);
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::ReleaseAudio, unlock(true)]
    );

    // Its download failed.
    let id = app.audio.next_id;
    app.on_matrix(MatrixEvent::AudioFetched {
        id,
        result: Err("the download failed".to_owned()),
    });
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert_eq!(toast(&app), "Could not play it: the download failed");
    assert!(!app.audio_caps().active);

    // Its bytes show a kind the page cannot play.
    app.audio.browser = Some(no_opus);
    select(&mut app, 2);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [unlock(false)]);
    let id = app.audio.next_id;
    bytes_arrive(&mut app, id, opus());
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert!(!app.audio_caps().active);

    // A sound that came is stopped as before, not let go of this way.
    app.audio.browser = Some(Formats::ALL);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let id = app.audio.next_id;
    bytes_arrive(&mut app, id, opus());
    page_asked(&mut app);
    app.perform(Action::PlayAudio);
    assert_eq!(page_asked(&mut app), [stop(id)]);
}

#[test]
fn in_the_terminal_a_sound_that_does_not_come_asks_nothing_of_a_page() {
    let dir = Dir::new("no-page");
    let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
    select(&mut app, 0);
    // Given up while it loads.
    app.perform(Action::PlayAudio);
    app.perform(Action::PlayAudio);
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)", "CancelAudio"]);
    assert!(page_asked(&mut app).is_empty());
    // Its download failed.
    app.perform(Action::PlayAudio);
    app.on_matrix(MatrixEvent::AudioFetched {
        id: 2,
        result: Err("the download failed".to_owned()),
    });
    assert!(!app.audio_caps().active);
    assert!(page_asked(&mut app).is_empty());
    // Bytes (as for a page) where there is none: the sound ends, nothing is asked.
    app.perform(Action::PlayAudio);
    bytes_arrive(&mut app, 3, opus());
    assert!(!app.audio_caps().active);
    assert!(app.take_audio_start().is_none());
    assert!(page_asked(&mut app).is_empty());
}

#[test]
fn a_browser_without_an_audio_element_names_no_player() {
    let (mut app, mut commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
    // The page found no audio element at its start: it told the app of no formats.
    app.audio.browser = None;
    select(&mut app, 0);
    assert!(!app.audio_caps().can_play);
    app.perform(Action::PlayAudio);
    assert_eq!(
        toast(&app),
        "This browser cannot play audio here; use Download original"
    );
    assert!(fetches(&mut commands).is_empty());
    assert!(page_asked(&mut app).is_empty());
    assert!(!app.audio_caps().active);
    // Space on it says nothing of mpv either.
    app.toast = None;
    app.on_event(key(KeyCode::Char(' ')));
    assert!(app.toast.is_none());
}

#[test]
fn in_the_browser_the_bottom_bars_playback_item_pauses_or_stops() {
    let (mut app, mut commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
    assert_eq!(app.playback_bar(), None);
    // While it loads: the bar says so, and a tap gives it up (the page lets go).
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    page_asked(&mut app);
    assert_eq!(
        app.playback_bar(),
        Some(PlaybackBar {
            voice: true,
            view: AudioView::Loading,
            can_pause: false,
            speed: Some(PlaybackSpeed::X1),
        })
    );
    app.click_status_playback();
    assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
    assert!(asked(&mut commands).contains(&"CancelAudio".to_owned()));
    assert_eq!(app.playback_bar(), None);

    // Before the element answers it cannot be paused: a tap stops it.
    app.perform(Action::PlayAudio);
    let id = app.audio.next_id;
    bytes_arrive(&mut app, id, opus());
    page_asked(&mut app);
    assert!(app.playback_bar().is_some_and(|bar| !bar.can_pause));
    app.click_status_playback();
    assert_eq!(page_asked(&mut app), [stop(id)]);
    assert_eq!(app.playback_bar(), None);

    // Once it answers: a tap pauses it in the page, and the bar shows what the page
    // says. Other audio says so.
    let mut app = {
        let (app, _commands) =
            browser_with(vec![audio_of("song", Some("audio/mpeg"))], Formats::ALL);
        app
    };
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    bytes_arrive(&mut app, 1, b"ID3\x04 an mp3".to_vec());
    update(&mut app, 1, PlayerEvent::Controllable);
    page_asked(&mut app);
    app.click_status_playback();
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::AudioControl {
            id: 1,
            control: Control::TogglePause,
        }]
    );
    let secs = Duration::from_secs;
    update(
        &mut app,
        1,
        PlayerEvent::State(Reported {
            position: Some(secs(2)),
            paused: true,
            length: Some(secs(9)),
        }),
    );
    assert_eq!(
        app.playback_bar(),
        Some(PlaybackBar {
            voice: false,
            view: AudioView::Playing {
                position: secs(2),
                length: Some(secs(9)),
                paused: true,
            },
            can_pause: true,
            speed: Some(PlaybackSpeed::X1),
        })
    );
}
