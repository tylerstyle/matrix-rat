/// A panic in the interface's loop is caught long enough to send what was
/// being written to the worker, then the order to stop. Before, the panic ended the
/// app with only what the last pause in typing had saved.
#[tokio::test]
async fn a_panic_in_the_loop_still_saves_the_draft() {
    use std::time::Duration;

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle.clone()),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    app.composer.insert("typed a moment ago");
    let caught = crate::shell::terminal::catching_panic(async {
        if app.composer.text().starts_with("typed") {
            panic!("the interface broke");
        }
    })
    .await;
    assert!(caught.is_err());
    crate::shell::terminal::save_draft_after_panic(
        &mut app,
        Some(&handle),
        Duration::from_millis(20),
    )
    .await;
    let mut said = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            MatrixCmd::SaveDraft { text, .. } => said.push(text),
            MatrixCmd::Shutdown => said.push("shutdown".to_owned()),
            _ => {}
        }
    }
    assert_eq!(said, ["typed a moment ago", "shutdown"]);
}

/// The same for files sent with a caption a moment before quitting: the caption is
/// the stored draft until the send queue holds them, and their answer is waited for.
/// Before, only a message's was: the caption of files sent just before quitting came
/// back at the next start, although it was sent.
#[tokio::test]
async fn quitting_waits_briefly_for_the_answer_to_files_just_sent() {
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::files::{Picked, Source};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    app.on_files(vec![Picked::Read(Source::Bytes {
        name: "notes.txt".to_owned(),
        mime: String::new(),
        data: b"notes".as_slice().into(),
        video: None,
        small: None,
    })]);
    app.composer.insert("the notes");
    crate::shell::terminal::apply_input_batch(
        vec![Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ))],
        &mut std::collections::VecDeque::new(),
        &mut app,
    );
    let mut send = None;
    let mut saved = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            MatrixCmd::SendFiles { send: number, .. } => send = Some(number),
            MatrixCmd::SaveDraft { text, .. } => saved.push(text),
            _ => {}
        }
    }
    assert_eq!(saved, ["the notes"]);
    assert!(app.texts_out());
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    worker
        .send(MatrixEvent::FilesSent(send.expect("the files")))
        .unwrap();
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    crate::shell::terminal::wait_for_text_answers(
        &mut app,
        &mut held,
        &mut events,
        Duration::from_secs(5),
    )
    .await;
    assert!(!app.texts_out());
    let cleared: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::SaveDraft { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(cleared, [String::new()]);
}

/// At quit: the answer to a message sent a moment ago is waited for, so that
/// the draft it emptied is removed once the send queue holds it (it would come back
/// at the next start); with no answer, quitting goes on after the wait, and the
/// draft stays stored.
#[tokio::test]
async fn quitting_waits_briefly_for_the_answer_to_a_message_just_sent() {
    use std::collections::VecDeque;
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::probes::TestProbes;
    use crate::theme::ColorScheme;

    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(TestProbes::default()),
        Some(handle),
        ColorScheme::Dark,
    );
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(Pane::Composer));
    let mut pending = VecDeque::new();
    let mut send_text = |app: &mut App, text: &str| {
        app.composer.insert(text);
        crate::shell::terminal::apply_input_batch(
            vec![Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))],
            &mut pending,
            app,
        );
    };
    let drafts_saved = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        let mut sent = None;
        let mut saved = Vec::new();
        while let Ok(command) = commands.try_recv() {
            match command {
                MatrixCmd::Send { send, .. } => sent = Some(send),
                MatrixCmd::SaveDraft { text, .. } => saved.push(text),
                _ => {}
            }
        }
        (sent, saved)
    };

    // Stored before it goes (it was typed a moment ago).
    send_text(&mut app, "hello");
    let (sent, saved) = drafts_saved(&mut commands);
    assert_eq!(saved, ["hello"]);
    assert!(app.texts_out());
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    worker
        .send(MatrixEvent::TextQueued(sent.expect("the message")))
        .unwrap();
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    crate::shell::terminal::wait_for_text_answers(
        &mut app,
        &mut held,
        &mut events,
        Duration::from_secs(5),
    )
    .await;
    assert!(!app.texts_out());
    assert_eq!(drafts_saved(&mut commands).1, [String::new()]);

    // No answer: the wait ends, and nothing is cleared.
    send_text(&mut app, "again");
    let (again, _) = drafts_saved(&mut commands);
    crate::shell::terminal::wait_for_text_answers(
        &mut app,
        &mut held,
        &mut events,
        Duration::from_millis(50),
    )
    .await;
    assert!(app.texts_out());
    assert!(drafts_saved(&mut commands).1.is_empty());

    // The answer was held already (it came while the external editor had the
    // terminal): taken from there at once. Before, it was waited for in vain.
    held.push(MatrixEvent::TextQueued(again.expect("the message")));
    crate::shell::terminal::wait_for_text_answers(
        &mut app,
        &mut held,
        &mut events,
        Duration::from_secs(1),
    )
    .await;
    assert!(!app.texts_out());
    // Taken from the held events, and the draft emptied.
    assert!(held.is_empty());
    assert_eq!(drafts_saved(&mut commands).1, [String::new()]);
}

/// A logout held when the app closes (it came while the external editor had the
/// terminal) is still carried out, after which what the worker says is read on.
/// Before, only the channel was read, and the held logout was lost.
#[tokio::test]
async fn a_held_logout_is_carried_out_at_close() {
    use crate::app::App;
    use crate::matrix::MatrixEvent;

    let mut app = App::demo();
    // A selection in the composer is one of the things a logout lets go of.
    app.composer.insert("words");
    app.composer.set_selection(Some((0, 5)));
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    held.push(MatrixEvent::LoggedOut);
    let (worker, mut events) = crate::matrix::matrix_event_channel();
    drop(worker);
    crate::shell::terminal::drain_at_close(&mut app, &mut held, &mut events).await;
    assert_eq!(app.composer.selection(), None);
    assert!(held.is_empty());
}

/// Messages out when the worker crashes come back as the crash's rescue gives them,
/// not one by one as the stopped work answers: the oldest on top, with one toast that
/// says they were kept. The answers come between the worker's word that it crashes
/// and `WorkerCrashed`, and go through the loop's drain like any.
#[tokio::test]
async fn messages_out_at_a_crash_come_back_oldest_on_top_with_one_toast() {
    use super::super::{App, Config, Duration, Instant, Paths};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let nowhere = std::env::temp_dir().join("matrix-rat-crash-answers-oldest-first");
    let paths = Paths {
        config_dir: nowhere.join("config"),
        data_dir: nowhere.join("data"),
        log_dir: nowhere.join("log"),
        runtime_dir: nowhere.join("run"),
        profile: "test-crash-answers".into(),
    };
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    let mut sent = Vec::new();
    for message in ["first", "second"] {
        app.composer.set_text(message);
        app.perform(crate::action::Action::Send);
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::Send { send, .. } = command {
                sent.push(send);
            }
        }
    }
    assert_eq!(sent.len(), 2);
    assert!(app.composer.is_empty());

    // The stopped work answers oldest first, as the timelines' queued work is dropped.
    let (events_tx, events) = crate::matrix::matrix_event_channel();
    for event in [
        MatrixEvent::WorkerCrashing,
        MatrixEvent::TextNotSent {
            send: sent[0],
            reason: "The connection stopped before it was sent".to_owned(),
        },
        MatrixEvent::TextNotSent {
            send: sent[1],
            reason: "The connection stopped before it was sent".to_owned(),
        },
        MatrixEvent::WorkerCrashed,
    ] {
        events_tx.send(event).unwrap();
    }
    let mut worker = crate::shell::terminal::WorkerLoopState {
        matrix: Some(handle),
        events: Some(events),
        alive: true,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    let first = worker
        .events
        .as_mut()
        .unwrap()
        .try_recv()
        .expect("the first event");
    let stop = crate::shell::terminal::drain_matrix_events(
        first,
        &mut worker.held,
        worker.events.as_mut(),
        &mut app,
        crate::shell::terminal::BatchLimits {
            time: Duration::from_secs(5),
            ..crate::shell::terminal::MATRIX_BATCH
        },
    );
    assert_eq!(stop, Some(crate::shell::terminal::WorkerStop::Crashed));
    worker.on_crash(&paths, &mut app, Instant::now());

    assert_eq!(app.composer.text(), "first\n\nsecond");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Connection stopped unexpectedly; restarting (unsent message kept)")
    );
}

/// A quit after a crash whose `WorkerCrashed` has not come yet (it waits until the
/// stores' files close, up to seconds) writes the open draft to
/// `pending-drafts.json`: the worker's command channel is closed, so the save the
/// quit would send there is lost. The messages the worker said the send queue holds,
/// held or still in the channel, are not written with it.
#[tokio::test]
async fn a_quit_before_a_crash_is_told_keeps_the_open_draft() {
    use super::super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-untold-crash-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle.clone()),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    // Two messages went before the crash, as the worker said: one answer held, one
    // still in the channel.
    let mut commands = commands;
    let mut sent = Vec::new();
    for message in ["see you at eight", "bring the keys"] {
        app.composer.set_text(message);
        app.perform(crate::action::Action::Send);
        while let Ok(command) = commands.try_recv() {
            if let crate::matrix::MatrixCmd::Send { send, .. } = command {
                sent.push(send);
            }
        }
    }
    assert_eq!(sent.len(), 2);
    app.composer.set_text("half-written reply");
    // The worker crashed: its command receiver went with the unwind, and the event
    // that tells it has not come.
    drop(commands);
    let (events_tx, events) = crate::matrix::matrix_event_channel();
    let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
    held.push(MatrixEvent::TextQueued(sent[0]));
    let _ = events_tx.send(MatrixEvent::TextQueued(sent[1]));
    drop(events_tx);
    let worker = crate::shell::terminal::WorkerLoopState {
        matrix: Some(handle),
        events: Some(events),
        alive: true,
        held,
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    let io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
    crate::shell::terminal::finish_drafts_and_worker_at_quit(&mut app, worker, io, &file, false)
        .await;

    let crate::app::PendingDraftsLoad::Ready(drafts) =
        crate::app::load_pending_drafts_for_user(&file, "@alice:x")
    else {
        panic!("the open draft must be written at quit");
    };
    let texts: Vec<(&str, &str)> = drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    assert_eq!(texts, vec![("!a:x", "half-written reply")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A login that is being saved when the app closes is finished by the worker
/// (`matrix::saving`), within a limit of its own that is longer than the three seconds
/// a worker with nothing to do gets here.
#[tokio::test(start_paused = true)]
async fn quitting_waits_longer_for_the_worker_while_the_login_screen_is_up() {
    use std::time::Duration;

    use super::super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle};

    for (login, waited) in [(true, 6), (false, 3)] {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle.clone()),
            crate::theme::ColorScheme::Dark,
        );
        if login {
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        }
        let (events_tx, events) = crate::matrix::matrix_event_channel();
        // The worker is done after six seconds.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(6)).await;
            drop(events_tx);
        });
        let worker = crate::shell::terminal::WorkerLoopState {
            matrix: Some(handle),
            events: Some(events),
            alive: true,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let nowhere = std::path::PathBuf::new();
        let io = crate::shell::terminal::PendingDraftsIo::new(nowhere.clone());
        let started = tokio::time::Instant::now();
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &nowhere, true,
        )
        .await;
        assert_eq!(started.elapsed().as_secs(), waited, "{login}");
    }
}

#[tokio::test]
async fn finish_worker_shutdown_waits_for_alive_dying_client_slot_within_bound() {
    use super::super::{App, Config, Duration, Instant};

    let dir =
        std::env::temp_dir().join(format!("matrix-rat-quit-slot-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let drafts_path = dir.join("pending-drafts.json");

    // 1. Dying client drops after 60 ms -> shutdown waits until it actually drops.
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let slot = handle.client_slot();
    slot.set_for_test(&client);
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        None,
        crate::theme::ColorScheme::Dark,
    );
    let worker = crate::shell::terminal::WorkerLoopState {
        matrix: None,
        events: None,
        alive: false,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: Some(slot.clone()),
        fence_deadline: None,
    };
    let dropper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(client);
    });
    let started = Instant::now();
    crate::shell::terminal::finish_worker_shutdown(
        &mut app,
        worker,
        &drafts_path,
        true,
        Duration::from_secs(2),
    )
    .await;
    dropper.await.unwrap();
    assert!(
        !slot.is_alive(),
        "quit tail must wait until the dying Client drops"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(50),
        "quit tail returned before dying Client dropped"
    );

    // 2. Stuck client never drops -> shutdown finishes within the bound.
    let (handle2, _cmds2) = crate::matrix::MatrixHandle::for_test();
    let stuck_client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let slot2 = handle2.client_slot();
    slot2.set_for_test(&stuck_client);
    let worker2 = crate::shell::terminal::WorkerLoopState {
        matrix: None,
        events: None,
        alive: false,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: Some(slot2.clone()),
        fence_deadline: None,
    };
    let bounded_start = Instant::now();
    crate::shell::terminal::finish_worker_shutdown(
        &mut app,
        worker2,
        &drafts_path,
        true,
        Duration::from_millis(120),
    )
    .await;
    assert!(slot2.is_alive());
    assert!(
        bounded_start.elapsed() < Duration::from_secs(1),
        "quit wait on stuck dying Client must remain bounded"
    );
    drop(stuck_client);
    let _ = std::fs::remove_dir_all(&dir);
}
