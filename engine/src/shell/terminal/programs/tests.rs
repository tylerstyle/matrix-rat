#[tokio::test]
async fn drain_or_abort_waits_for_quick_tasks_and_aborts_hung_ones() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct OnDrop(Arc<AtomicBool>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let mut quick = tokio::task::JoinSet::new();
    let finished = Arc::new(AtomicBool::new(false));
    let mark = Arc::clone(&finished);
    quick.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        mark.store(true, Ordering::SeqCst);
    });
    assert!(
        crate::shell::terminal::drain_or_abort(&mut quick, std::time::Duration::from_secs(1)).await
    );
    assert!(finished.load(Ordering::SeqCst));

    let mut hung = tokio::task::JoinSet::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = OnDrop(Arc::clone(&dropped));
    hung.spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });
    // Let the spawned task start so the drop guard lives inside its future.
    tokio::task::yield_now().await;
    assert!(
        !crate::shell::terminal::drain_or_abort(&mut hung, std::time::Duration::from_millis(30))
            .await
    );
    assert!(dropped.load(Ordering::SeqCst));
    assert!(hung.is_empty());
}

/// mpv gets a control socket in the private folder of sounds, where a path that
/// long can be a socket's address (the test's folder may be too deep for one);
/// other players get none.
#[test]
fn mpv_gets_its_socket_named_by_the_shell() {
    use crate::audio::{Kind, Player, Request, TempAudio};
    let root = crate::notify::tests::TempDir::new("shell-socket");
    let request = |kind| {
        let file = TempAudio::create(&root.0, Some("audio/ogg"), b"OggS").unwrap();
        let (_control, receiver) = tokio::sync::mpsc::unbounded_channel();
        Request {
            id: 1,
            player: Player::for_test("/bin/true".into(), kind),
            file: std::sync::Arc::new(file),
            socket: None,
            speed: crate::audio::PlaybackSpeed::X1,
            control: receiver,
        }
    };
    let mut mpv = request(Kind::Mpv);
    crate::shell::terminal::name_socket(&mut mpv, &root.0);
    assert_eq!(
        mpv.socket.is_some(),
        crate::audio::socket_path(&root.0).is_some()
    );
    assert!(
        mpv.socket
            .as_ref()
            .is_none_or(|socket| socket.starts_with(&root.0))
    );
    let mut other = request(Kind::PwPlay);
    crate::shell::terminal::name_socket(&mut other, &root.0);
    assert!(other.socket.is_none());
}

/// A4-6: A panic inside any shell child runner (`players`, `recorders`, `note_programs`,
/// `summaries`, `conversions`) delivers its fallback failure update instead of silently
/// leaving `App` guards (like `conversion_refuses_send`) wedged forever.
#[tokio::test]
async fn shell_child_join_set_panics_deliver_failure_updates() {
    let mut set = crate::rt::JoinSet::new();

    let (player_tx, mut player_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(crate::shell::terminal::spawn_guarded_shell_child(
        "shell::player",
        async { panic!("synthetic player panic") },
        player_tx,
        || crate::audio::PlayerUpdate {
            id: 1,
            event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed),
        },
    ));

    let (record_tx, mut record_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(crate::shell::terminal::spawn_guarded_shell_child(
        "shell::recorder",
        async { panic!("synthetic recorder panic") },
        record_tx,
        || crate::audio::record::RecordUpdate {
            id: 2,
            event: crate::audio::record::RecordEvent::Failed(
                crate::audio::record::Failure::Capture,
            ),
        },
    ));

    let (note_tx, mut note_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(crate::shell::terminal::spawn_guarded_shell_child(
        "shell::note",
        async { panic!("synthetic note panic") },
        note_tx,
        || crate::textcmd::Done {
            id: 3,
            result: Err(crate::textcmd::Failure::Exit(None)),
        },
    ));

    let (summary_tx, mut summary_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(crate::shell::terminal::spawn_guarded_shell_child(
        "shell::summary",
        async { panic!("synthetic summary panic") },
        summary_tx,
        || crate::catchup::Done {
            id: 4,
            outcome: crate::catchup::Outcome::Failed(crate::catchup::Failure::Exit),
        },
    ));

    let (video_tx, mut video_rx) = tokio::sync::mpsc::unbounded_channel();
    set.spawn(crate::shell::terminal::spawn_guarded_shell_child(
        "shell::transcode",
        async { panic!("synthetic transcode panic") },
        video_tx,
        || crate::transcode::Update {
            id: 5,
            event: crate::transcode::Event::Failed,
        },
    ));

    while set.join_next().await.is_some() {}

    assert!(matches!(
        player_rx.try_recv().unwrap(),
        crate::audio::PlayerUpdate {
            id: 1,
            event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed)
        }
    ));
    assert!(matches!(
        record_rx.try_recv().unwrap(),
        crate::audio::record::RecordUpdate {
            id: 2,
            event: crate::audio::record::RecordEvent::Failed(_)
        }
    ));
    assert!(matches!(
        note_rx.try_recv().unwrap(),
        crate::textcmd::Done {
            id: 3,
            result: Err(_)
        }
    ));
    assert!(matches!(
        summary_rx.try_recv().unwrap(),
        crate::catchup::Done {
            id: 4,
            outcome: crate::catchup::Outcome::Failed(_)
        }
    ));
    assert!(matches!(
        video_rx.try_recv().unwrap(),
        crate::transcode::Update {
            id: 5,
            event: crate::transcode::Event::Failed
        }
    ));
}

/// Production `spawn_wav_temp_file` (called by `terminal::run`) executes
/// `TempAudio::create` off the async UI thread (different `ThreadId` on a
/// `current_thread` runtime) and delivers the created file on the reply channel.
#[tokio::test(flavor = "current_thread")]
async fn spawn_wav_temp_file_runs_off_async_ui_thread() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-wav-prod-offload-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    *crate::locks::lock_or_recover(&crate::shell::terminal::LAST_WAV_THREAD) = None;
    let ui_thread = std::thread::current().id();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = crate::rt::JoinSet::new();

    crate::shell::terminal::spawn_wav_temp_file(
        crate::app::WavRequest {
            id: 55,
            dir: dir.clone(),
        },
        tx,
        &mut tasks,
    );
    let (req, created) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("spawn_wav_temp_file must reply")
        .expect("channel open");
    assert_eq!(req.id, 55);
    let temp = created.expect("TempAudio::create succeeds");
    assert!(temp.path().exists());

    let worker_thread = crate::locks::lock_or_recover(&crate::shell::terminal::LAST_WAV_THREAD)
        .take()
        .expect("create_wav_temp_file_sync must record its worker thread");
    assert_ne!(
        worker_thread, ui_thread,
        "production spawn_wav_temp_file must run off the async UI thread"
    );
    drop(temp);
    let _ = std::fs::remove_dir_all(&dir);
}
