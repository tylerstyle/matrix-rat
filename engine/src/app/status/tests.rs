use std::time::Duration;

use crate::app::tests::{connected, drain, redraw};
use crate::app::{App, WorkerState};
use crate::input::InputEvent;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, SyncStatus, SyncTrouble};
use crate::time::Instant;

/// A note of more than a few words takes longer to read, also in a window where all of it
/// fits.
#[test]
fn a_long_note_stays_longer_than_a_short_one() {
    let (mut app, mut terminal, _commands) = connected();
    let mut stays = |note: &str, seconds| {
        app.on_matrix(MatrixEvent::ActionFailed(note.into()));
        redraw(&mut app, &mut terminal);
        let (_, since) = app.toast.as_mut().unwrap();
        *since = Instant::now()
            .checked_sub(Duration::from_secs(seconds))
            .unwrap();
        app.on_tick();
        app.toast.is_some()
    };
    assert!(stays("Could not send: offline", 2));
    assert!(!stays("Could not send: offline", 4));
    let long = "@bob:example.org asks to verify you, but this device is not verified itself.";
    assert!(stays(long, 7));
    assert!(!stays(long, 9));
}

#[test]
fn nudge_sync_sends_command_only_when_connected_and_logged_in() {
    let mut app = App::demo();
    // Demo (no worker): no-op.
    app.nudge_sync();

    let (handle, mut commands) = MatrixHandle::for_test();
    app.connect_for_test(handle);
    app.nudge_sync();
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::NudgeSync)));

    // Logged out: no-op.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.is_logged_out());
    app.nudge_sync();
    assert!(commands.try_recv().is_err());
}

/// The terminal asks the worker to see to the sync when its window comes back after
/// a while away (gently: a sync that answered within a long poll is left as it is),
/// and when the clocks say the machine slept or the app was stopped (the worker's
/// timers, its watchdog's too, stood still meanwhile); not for a short blur, a steady
/// clock, or a wall clock set back.
#[test]
fn the_terminal_sees_to_the_sync_after_time_away_and_after_a_sleep() {
    let (mut app, _terminal, mut commands) = connected();
    let count = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let seen = drain(commands);
        let of = |name: &str| seen.iter().filter(|command| *command == name).count();
        (of("NudgeSyncAfterFocus"), of("NudgeSync"))
    };
    count(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.on_event(InputEvent::FocusGained);
    assert_eq!(count(&mut commands), (0, 0), "a short blur");
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(31));
    assert!(app.focus_lost_at.is_some());
    app.on_event(InputEvent::FocusGained);
    assert_eq!(count(&mut commands), (1, 0), "back after half a minute");

    let mono = Instant::now();
    let wall = crate::time::SystemTime::now();
    let ms = Duration::from_millis;
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + ms(250));
    assert_eq!(count(&mut commands), (0, 0), "a steady clock");
    // The machine slept ten minutes: the monotonic clock stood still.
    app.clock_tick(mono + ms(500), wall + Duration::from_secs(600));
    assert_eq!(count(&mut commands), (0, 1), "after a sleep");
    // The app was stopped for a minute: both clocks went on, no tick came.
    app.clock_tick(mono + ms(60_500), wall + Duration::from_secs(660));
    assert_eq!(count(&mut commands), (0, 1), "after a stop");
    // The wall clock was set back an hour.
    app.clock_tick(mono + ms(60_750), wall);
    assert_eq!(count(&mut commands), (0, 0), "a clock set back");
}

/// The browser has its own (page shown again, back online): neither the focus nor the
/// clocks nudge there, and the clocks are not even read. Logged out, nothing is sent.
#[test]
fn the_sync_is_left_alone_by_the_browser_a_logged_out_app_and_a_stopped_worker() {
    let (mut app, _terminal, mut commands) = connected();
    let ms = Duration::from_millis;
    app.set_platform(crate::platform::Platform::Browser);
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.on_tick();
    assert!(
        app.clock_seen.is_none(),
        "the browser reads no clock for this"
    );
    let (mono, wall) = (Instant::now(), crate::time::SystemTime::now());
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the browser"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "logged out"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.worker_state = WorkerState::Stopped;
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the worker stopped"
    );

    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::SessionRestarting);
    drain(&mut commands);
    app.on_event(InputEvent::FocusLost);
    app.focus_lost_at = Instant::now().checked_sub(Duration::from_secs(60));
    app.on_event(InputEvent::FocusGained);
    app.clock_seen = None;
    app.clock_tick(mono, wall);
    app.clock_tick(mono + ms(250), wall + Duration::from_secs(600));
    assert!(
        !drain(&mut commands)
            .iter()
            .any(|c| c.starts_with("NudgeSync")),
        "the session starting again"
    );
}

#[test]
fn pause_and_resume_sync_send_commands_only_when_connected_and_logged_in() {
    let mut app = App::demo();
    app.pause_sync();
    app.resume_sync();

    let (handle, mut commands) = MatrixHandle::for_test();
    app.connect_for_test(handle);
    app.pause_sync();
    app.resume_sync();
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::PauseSync)));
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::ResumeSync)));

    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.is_logged_out());
    app.pause_sync();
    app.resume_sync();
    assert!(commands.try_recv().is_err());
}

/// What has not come from the server yet does not come "in a moment" while nothing reaches it.
#[test]
fn without_a_connection_that_is_said_instead_of_what_is_not_known_yet() {
    use crate::not_yet::UNREACHED;
    let not_yet = [
        crate::manage::PERMISSIONS_NOT_YET,
        crate::manage::PAST_NOT_YET,
        crate::not_yet::LISTED_NOT_YET,
        crate::not_yet::ENCRYPTED_NOT_YET,
        crate::not_yet::REQUEST_NOT_YET,
        crate::not_yet::ROOM_NOT_YET,
    ];
    let (mut app, _, _commands) = connected();
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    let told = |app: &mut App, why: &str| {
        app.show_toast(why);
        let (notice, _) = app.toast.take().unwrap();
        assert_eq!(notice, app.or_unreached(why), "{why}");
        notice
    };
    for why in not_yet {
        assert_eq!(told(&mut app, why), why);
    }
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    for why in not_yet {
        assert_eq!(told(&mut app, why), UNREACHED, "{why}");
    }
    // What is known is the reason all the same.
    let known = "You do not have permission to pin messages";
    assert_eq!(told(&mut app, known), known);
    // A server that answers the sync with an error is there, and what it did not say is not known.
    app.on_matrix(MatrixEvent::SyncTrouble(SyncTrouble {
        why: "HTTP 502".into(),
        at: "12:00".into(),
        in_a_row: 3,
        reload: false,
        answered: true,
    }));
    for why in not_yet {
        assert_eq!(told(&mut app, why), why);
    }
    // Nor does the demo lack a connection: it has none to lose.
    for why in not_yet {
        assert_eq!(told(&mut App::demo(), why), why);
    }
}
