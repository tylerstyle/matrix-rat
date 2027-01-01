use std::path::PathBuf;

use crate::action::Action;
use crate::app::playback::tests::{
    Dir, app_with, browser_with, bytes_arrive, fetched, key, opus, page_asked, select, toast,
    update, voice,
};
use crate::app::{App, OsRequest};
use crate::audio::{Control, Formats, PlaybackSpeed, PlayerEvent};
use crate::input::{KeyCode, KeyModifiers};
use crate::model::{Room, RoomKind};

#[test]
fn playback_speed_cycles_persists_and_drives_mpv_live() {
    use crate::config::Config;
    use crate::storage::{Key, MemStorage, Storage};
    use crate::ui::hit::HitId;

    let dir = Dir::new("speed-mpv");
    let storage = MemStorage::default();
    let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        Box::new(crate::probes::NothingHere),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.set_config_stored(true);
    app.set_audio_dir(dir.0.clone());
    app.set_test_player(crate::audio::Kind::Mpv, PathBuf::from("/bin/true"));
    let mut alpha = Room::new("!r:example.org", "Alpha", RoomKind::Room);
    alpha.messages = vec![voice("v1", true)];
    app.rooms = vec![alpha];
    app.active = 0;

    // X cycles 1x -> 1.25x -> 1.5x -> 2x -> 1x and persists `audio_speed`.
    select(&mut app, 0);
    assert_eq!(app.audio.speed, PlaybackSpeed::X1);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 1, &dir);
    assert_eq!(request.speed, PlaybackSpeed::X1);

    // Before mpv reports Controllable (e.g. socket never reached), pressing X still
    // queues Control::SetSpeed, keeps started_speed on the bar, and toasts
    // "from the next play".
    app.on_event(key(KeyCode::Char('X')));
    assert_eq!(app.audio.speed, PlaybackSpeed::X1_25);
    assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1));
    assert!(
        toast(&app).contains("from the next play"),
        "expected next-play toast when mpv is not yet controllable: {}",
        toast(&app)
    );
    assert_eq!(
        request.control.try_recv().ok(),
        Some(Control::SetSpeed(PlaybackSpeed::X1_25))
    );
    let saved = Config::load_from(&storage).unwrap();
    assert_eq!(saved.audio_speed, PlaybackSpeed::X1_25);
    assert_eq!(
        app.setting_value(crate::modal::Setting::PlaybackSpeed),
        "1.25×"
    );

    // Once mpv connects its socket (Controllable), bar reflects live speed.
    // When no AudioSpeed pill was drawn on the last frame (e.g. scrolled off-screen
    // or voice draft preview), X still gives toast feedback.
    update(&mut app, 1, PlayerEvent::Controllable);
    assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_25));
    app.toast = None;
    app.hits.clear();
    app.on_event(key(KeyCode::Char('X'))); // 1.5x with no pill in HitMap -> toast shown
    assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
    assert_eq!(toast(&app), "Playback speed: 1.5×");
    assert_eq!(
        request.control.try_recv().ok(),
        Some(Control::SetSpeed(PlaybackSpeed::X1_5))
    );

    // Render timeline so the clickable speed pill is in HitMap, then click it:
    // advances to 2x live with no redundant toast and without stopping playback.
    app.toast = None;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let speed_rect = app
        .hits
        .rect_of(HitId::AudioSpeed)
        .expect("speed pill hit rect on playing audio row");
    app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
        kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
        column: speed_rect.x,
        row: speed_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.audio.speed, PlaybackSpeed::X2);
    assert!(
        app.toast.is_none(),
        "no toast needed when visible speed pill updated in place"
    );
    assert!(
        app.audio.current.is_some(),
        "clicking speed pill must not stop audio"
    );
    assert_eq!(
        request.control.try_recv().ok(),
        Some(Control::SetSpeed(PlaybackSpeed::X2))
    );

    // Next play starts with the persisted speed (2x).
    app.stop_audio();
    app.perform(Action::PlayAudio);
    let req2 = fetched(&mut app, 2, &dir);
    assert_eq!(req2.speed, PlaybackSpeed::X2);

    // Cycle back to 1x via Settings step.
    app.change_setting(crate::modal::Setting::PlaybackSpeed, 1);
    assert_eq!(app.audio.speed, PlaybackSpeed::X1);
    let raw = String::from_utf8(storage.read(&Key::Config).unwrap().unwrap()).unwrap();
    assert!(raw.contains("audio_speed = \"1x\""), "{raw}");
}

#[test]
fn ffplay_applies_speed_from_next_play_and_paplay_is_greyed_with_reason() {
    use crate::modal::Setting;
    use crate::palette::{Palette, Target};
    use crate::ui::hit::HitId;

    let dir = Dir::new("speed-ff-pa");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    app.set_test_player(crate::audio::Kind::Ffplay, PathBuf::from("/bin/true"));
    select(&mut app, 0);

    // Stepping during Phase::Loading (before bytes arrive) applies to THIS play, so
    // the toast does NOT say "from the next play".
    app.perform(Action::PlayAudio);
    app.perform(Action::PlaybackSpeed); // 1.25x while loading
    assert_eq!(app.audio.speed, PlaybackSpeed::X1_25);
    assert_eq!(toast(&app), "Playback speed: 1.25×");
    let mut req1 = fetched(&mut app, 1, &dir);
    assert_eq!(req1.speed, PlaybackSpeed::X1_25);
    assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_25));

    // Changing speed while ffplay is playing saves 1.5x for the next play, sends no
    // IPC, keeps the bar showing the playing speed (1.25x), and explains why.
    app.perform(Action::PlaybackSpeed);
    assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
    assert_eq!(
        app.audio_bar_speed(),
        Some(PlaybackSpeed::X1_25),
        "bar must keep showing started_speed while ffplay plays"
    );
    assert!(req1.control.try_recv().is_err());
    assert!(
        toast(&app).contains("next play with ffplay"),
        "got toast: {}",
        toast(&app)
    );
    app.stop_audio();
    app.perform(Action::PlayAudio);
    let req2 = fetched(&mut app, 2, &dir);
    assert_eq!(req2.speed, PlaybackSpeed::X1_5);
    assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_5));

    // Switch to paplay: speed action + setting are greyed with the reason and bar omits pill.
    app.stop_audio();
    app.set_test_player(crate::audio::Kind::Paplay, PathBuf::from("/bin/true"));
    assert_eq!(app.audio_speed_refused(), Some("needs mpv or ffplay"));
    assert_eq!(app.audio_bar_speed(), None);
    let palette = Palette::open(app.palette_context());
    let act_entry = palette
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::PlaybackSpeed))
        .expect("PlaybackSpeed action in palette");
    assert!(!act_entry.enabled);
    assert!(
        act_entry.title.contains("needs mpv or ffplay"),
        "{}",
        act_entry.title
    );
    let set_entry = palette
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::Setting(Setting::PlaybackSpeed)))
        .expect("PlaybackSpeed setting in palette");
    assert!(!set_entry.enabled);
    assert!(
        set_entry
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("needs mpv or ffplay")),
        "{:?}",
        set_entry.hint
    );

    // Pressing X with paplay leaves speed unchanged and explains why.
    app.perform(Action::PlaybackSpeed);
    assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
    assert!(
        toast(&app).contains("needs mpv or ffplay"),
        "{}",
        toast(&app)
    );

    // While playing with paplay, the inline bar has no clickable AudioSpeed pill.
    app.perform(Action::PlayAudio);
    let _req3 = fetched(&mut app, 3, &dir);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.hits.rect_of(HitId::AudioSpeed).is_none());
}

/// "Playback speed unavailable: not over SSH" said that it can be had everywhere but there.
#[test]
fn why_the_speed_cannot_be_changed_reads_on_from_what_it_is_about() {
    let dir = Dir::new("speed-ssh");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    app.audio.ssh = true;
    app.perform(Action::PlaybackSpeed);
    assert_eq!(toast(&app), "Playback speed: not over SSH");
}

/// The palette asked for a voice message to be selected, and one was.
#[test]
fn a_selected_sound_that_cannot_be_played_here_is_told_why() {
    use crate::app::App;
    use crate::audio::NoPlayer;
    use crate::modal::Modal;
    use crate::palette::Target;

    type Case = (fn(&mut App), &'static str);
    let cases: [Case; 4] = [
        (|app| app.audio.ssh = true, "not over SSH"),
        (
            |app| app.audio.player = Err(NoPlayer::NoneFound),
            "no audio player found",
        ),
        (
            |app| app.matrix = None,
            "the demo has no account to do this with",
        ),
        (
            |app| app.timeline.selected = None,
            "select a voice or audio message first",
        ),
    ];
    for (arrange, why) in cases {
        let dir = Dir::new("not-played");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        select(&mut app, 0);
        arrange(&mut app);
        app.perform(Action::OpenPalette);
        let Some(Modal::Palette(palette)) = &app.modal else {
            panic!("the palette opens");
        };
        let play = Target::Action(Action::PlayAudio);
        let mut shown = palette.filtered.iter();
        let row = shown.position(|at| palette.entries[*at].target == play);
        app.run_palette_at(row.expect("it is listed"));
        let Some(Modal::Palette(palette)) = &app.modal else {
            panic!("it stays open: {why}");
        };
        let expected = format!("Play voice or audio message: {why}");
        assert_eq!(palette.refusal(), Some(expected.as_str()));
    }
}

#[test]
fn browser_audio_bar_and_play_requests_follow_playback_speed() {
    use crate::ui::hit::HitId;

    let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
    select(&mut app, 0);
    // Set 1.5x before playing: PlayAudio carries X1_5 (clear pre-play toast so the
    // browser bottom bar shows the live audio controls + speed pill).
    app.perform(Action::PlaybackSpeed); // 1.25x
    app.perform(Action::PlaybackSpeed); // 1.5x
    app.toast = None;
    app.perform(Action::PlayAudio);
    page_asked(&mut app);
    bytes_arrive(&mut app, 1, opus());
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::PlayAudio {
            id: 1,
            bytes: opus(),
            mime: "audio/ogg",
            voice: true,
            speed: PlaybackSpeed::X1_5,
        }]
    );
    update(&mut app, 1, PlayerEvent::Controllable);

    // Clicking the speed pill on the browser bottom bar sends live Control::SetSpeed(X2).
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let bottom_row = 23u16;
    let bar_col = (0..120u16)
        .find(|&x| app.hits.at(x, bottom_row) == Some(HitId::AudioSpeed))
        .expect("bottom bar carries AudioSpeed pill on row 23");
    app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
        kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
        column: bar_col,
        row: bottom_row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.audio.speed, PlaybackSpeed::X2);
    assert_eq!(
        page_asked(&mut app),
        [OsRequest::AudioControl {
            id: 1,
            control: Control::SetSpeed(PlaybackSpeed::X2),
        }]
    );
    assert_eq!(app.playback_bar().unwrap().speed, Some(PlaybackSpeed::X2));
    // Live speed step must not overwrite the browser bottom bar with a toast, so a
    // second consecutive click on the speed pill advances cleanly to 1x.
    assert!(app.toast.is_none());
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let bar_col2 = (0..120u16)
        .find(|&x| app.hits.at(x, bottom_row) == Some(HitId::AudioSpeed))
        .expect("AudioSpeed pill remains clickable after live speed step");
    app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
        kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
        column: bar_col2,
        row: bottom_row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.audio.speed, PlaybackSpeed::X1);
}
