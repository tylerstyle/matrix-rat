//! The terminal's shell: the event loop ([`run`]), which carries out what the app asks
//! of the terminal and the machine and hands it what happens there.
//!
//! In here is the loop itself, from the start to the last step of the quit. What it is made of:
//!
//! | File | Holds |
//! |---|---|
//! | `modes.rs` | taking the terminal and handing it back as it was |
//! | `termquery.rs` | what the terminal is asked at the start, and its answers |
//! | `input.rs` | keys, clicks and pastes on their way to the app |
//! | `frame.rs`, `backend.rs` | writing a frame |
//! | `motion.rs` | pictures that play, between the frames |
//! | `worker.rs` | the Matrix worker's news, and starting it again after a crash |
//! | `desktop.rs`, `icon_cache.rs` | what the app asks of the desktop; the icon files of notifications |
//! | `programs.rs` | tasks for the programs that run beside the app |
//! | `external_editor.rs` | the user's own editor has the terminal meanwhile |
//! | `fs_runner.rs` | looking at files where a disk may hang |
//! | `drafts_file.rs` | the drafts that the store could not take |
//! | `quitting.rs` | the app ends |

pub(crate) mod backend;
mod desktop;
mod drafts_file;
pub mod external_editor;
mod frame;
pub(crate) mod fs_runner;
pub mod icon_cache;
/// The terminal's input, in a module of its own so that the rest of this file cannot
/// reach the stream inside it.
mod input;
mod modes;
mod motion;
mod programs;
mod quitting;
pub mod termquery;
mod worker;

use std::collections::VecDeque;
use std::io::Stdout;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::Event as CrosstermEvent;
use ratatui::Terminal;
use tokio::signal::unix::{SignalKind, signal};

use self::backend::TermBackend;
use self::desktop::carry_out;
use self::drafts_file::{PENDING_DRAFTS_IO_TIMEOUT, PendingDraftsIo};
use self::frame::{draw_frame, flush_images};
use self::input::{InputEnd, apply_input_batch, apply_input_queue};
use self::programs::{
    drain_or_abort, name_socket, reap_shell_join_set, spawn_guarded_shell_child,
    spawn_wav_temp_file,
};
use self::quitting::{
    PANIC_SAVE_WAIT, catching_panic, finish_drafts_and_worker_at_quit, save_draft_after_panic,
    stop_worker_early,
};
use self::worker::{MATRIX_BATCH, WorkerLoopState, WorkerRestartBudget, drain_matrix_events};
use crate::app::App;
use crate::config::Config;
use crate::matrix::{self, MatrixEvent};
use crate::paths::Paths;
use crate::rt::{self, MissedTickBehavior};
use crate::shell::event_batch::WorkerStop;
use crate::time::Instant;

pub use self::desktop::copy_to_clipboard;
pub use self::frame::FrameWriter;
pub use self::modes::{
    Asked, TerminalGuard, absorb_reader_wake, ask_for_doctor, clear, release, restore, resume,
    set_mouse, set_window_title, suspend,
};

// Only the tests name these by way of this file.
#[cfg(test)]
use self::{
    desktop::open_with,
    drafts_file::{
        leave_pending_drafts_bounded, persist_pending_drafts_on_quit,
        remove_or_set_aside_pending_drafts_sync,
    },
    frame::write_frame_tail,
    input::{DRAIN_MAX_INPUT, InputBatch, coalesce_terminal_events, next_input_batch},
    programs::LAST_WAV_THREAD,
    quitting::{drain_at_close, finish_worker_shutdown, wait_for_text_answers},
    worker::WORKER_CLIENT_DROP_FENCE,
};
#[cfg(test)]
use crate::shell::event_batch::BatchLimits;

pub type Tui = Terminal<TermBackend<FrameWriter<Stdout>>>;

/// Short yield before drawing the next progressive image-encode batch (native
/// `NATIVE_ENCODE_PER_FRAME` budget), keeping input responsive without waiting 250 ms.
const PROGRESSIVE_DRAW_WAIT: Duration = Duration::from_millis(8);

pub async fn run(paths: &Paths, config: &Config, demo: bool, target: Option<String>) -> Result<()> {
    // Spawn the Matrix worker before D-Bus portal and stdin terminal queries so keyring,
    // SQLite store opens, and SyncService setup overlap with OS/SSH round-trips. Any
    // startup error below explicitly shuts the worker down before returning.
    let (matrix, matrix_events) = if demo {
        (None, None)
    } else {
        // The app always has the back-pagination queue; the setting says only whether
        // the search history is fetched.
        let options = matrix::WorkerOptions::app(config.secret_store, config.search_history);
        let (handle, events) = matrix::spawn_with(paths.clone(), options);
        (Some(handle), Some(events))
    };

    let init = async {
        let (portal_scheme, scheme_watch) = crate::portal::SchemeWatch::start().await;
        let guard = TerminalGuard::enter(config.mouse, config.window_title)?;
        // Terminal queries (image protocol, kitty keyboard protocol, background colour)
        // go here in a single round-trip: on the alternate screen, where a terminal that
        // prints a question instead of answering does no harm, before mouse/focus reports
        // and before the event stream.
        guard.alternate_screen()?;
        let (graphics, term_reply) =
            crate::images::Graphics::detect_with_term(config.images, portal_scheme.is_none());
        guard.set_kitty_graphics(matches!(
            graphics.protocol,
            Some(crate::images::Protocol::Kitty { .. })
        ));
        guard.set_keyboard_enhanced(term_reply.is_some_and(|r| r.keyboard_enhanced));
        let initial_scheme = crate::portal::resolve_initial_scheme(portal_scheme, term_reply);
        let text_sizing = term_reply.is_some_and(|r| r.text_sizing);
        let placeholders_broken = term_reply.is_some_and(|r| r.placeholders_broken);
        let terminal = guard.activate()?;
        // Without these, a kill or a closed terminal window would skip all cleanup.
        let sigterm = signal(SignalKind::terminate())?;
        let sighup = signal(SignalKind::hangup())?;
        let theme_watch = crate::watch::ThemeWatch::start(paths)?;
        Ok::<_, anyhow::Error>((
            guard,
            terminal,
            graphics,
            text_sizing,
            placeholders_broken,
            initial_scheme,
            scheme_watch,
            sigterm,
            sighup,
            theme_watch,
        ))
    }
    .await;

    let (
        guard,
        mut terminal,
        graphics,
        text_sizing,
        placeholders_broken,
        initial_scheme,
        mut scheme_watch,
        mut sigterm,
        mut sighup,
        mut theme_watch,
    ) = match init {
        Ok(parts) => parts,
        Err(err) => {
            stop_worker_early(matrix, matrix_events).await;
            return Err(err);
        }
    };

    let mut events = input::TerminalInput::new();
    let mut tick = rt::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut app = App::new_in_scheme(
        config,
        Box::new(crate::storage::FsStorage::new(paths)),
        Box::new(crate::probes::NativeProbes),
        matrix.clone(),
        initial_scheme,
    );
    // As the terminal answered before the event stream existed: never asked again.
    app.set_keyboard_enhanced(guard.keyboard_enhanced());
    app.set_text_sizing(text_sizing);
    app.set_placeholders_broken(placeholders_broken);
    // Offload `/upload` completion/stat, avatar preparation, and key export/import stat
    // checks onto FsRunner's bounded detached threads so a hung mount (NFS/SSHFS/FUSE)
    // cannot freeze the UI thread or starve Tokio's blocking pool.
    app.set_async_fs_queries(true);
    // The demo is for looking around: what is changed there is not written into the
    // real configuration, and any local crash note from a real run is not loaded.
    if !demo {
        app.set_config_stored(true);
        // Read when a session is up: whose list it is must be known first.
        app.set_saved_stored(true);
        app.set_crash_note(
            crate::crash::read_note_file(&paths.crash_note_file()).map(|note| note.format()),
        );
    }
    app.set_startup_target(target);
    // Copies of sounds and mpv's sockets, and converted videos; what an earlier run left
    // there goes now. Kept synchronous before the loop rather than deferred to a
    // background task: a deferred sweep could delete fresh temp sounds, mpv sockets, or
    // converted videos created by this run.
    crate::audio::remove_leftovers(&paths.audio_dir());
    crate::transcode::remove_leftovers(&paths.video_dir());
    // So do pictures pasted from the clipboard that a killed run left unsent, and the
    // files of an editor open when it was killed.
    crate::clipboard::remove_leftovers(&paths.compose_dir());
    crate::editor::remove_leftovers(&paths.compose_dir());
    // And what a download or an archive being written left in the download folder: a
    // hidden, decrypted `.part` of a run that was killed (`files::remove_leftovers`). In
    // the background: that folder may be large, or on a slow network share, and the
    // first frame need not wait for it. What this run writes meanwhile is never taken
    // for a leftover (its process runs).
    if !demo {
        let downloads = app.download_dir();
        drop(tokio::task::spawn_blocking(move || {
            crate::files::remove_leftovers(&downloads);
        }));
        // Sweep cut-off `pending-drafts.json.<pid>-<n>.new` write halves without
        // touching `pending-drafts.json` itself (safe for profiles held as newer),
        // bounded: a hung data folder does not hold the start.
        let drafts_file = paths.pending_drafts_file();
        let _ = rt::timeout(
            PENDING_DRAFTS_IO_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                crate::storage::remove_written_halves(&drafts_file);
            }),
        )
        .await;
    }
    app.set_audio_dir(paths.audio_dir());
    // The demo keeps no notes in a file, as it writes no settings. Offline drafts from a
    // prior disconnected quit stay untouched on disk until a session reaches `LoggedIn`.
    if !demo {
        app.keep_notes_stored(paths.audio_dir());
    }
    if demo {
        app.add_demo_space();
        app.maybe_open_startup_target();
    }
    let notify_icons = Arc::new(icon_cache::IconCache::new(paths.notify_icons_dir()));
    struct NotifyCacheGuard(Arc<icon_cache::IconCache>);
    impl Drop for NotifyCacheGuard {
        fn drop(&mut self) {
            self.0.clear();
        }
    }
    let _notify_cache_guard = NotifyCacheGuard(Arc::clone(&notify_icons));
    let mut encoded_images = app.start_images(graphics);
    // Bound newly-encoded inline pictures per draw frame so media-heavy rooms stream in
    // smoothly across a few frames instead of stalling the UI thread.
    app.images
        .set_encode_budget(Some(crate::images::NATIVE_ENCODE_PER_FRAME));
    // Clicks on desktop notifications come back here, as the room to open.
    let (notice_clicks, mut clicked) =
        tokio::sync::mpsc::unbounded_channel::<crate::notify::Click>();
    // Pictures read from the clipboard come back here.
    let (pasted, mut pasted_back) = tokio::sync::mpsc::unbounded_channel();
    // What the audio players say comes back here; their tasks end with them.
    let (player_news, mut player_back) = tokio::sync::mpsc::unbounded_channel();
    let mut players = rt::JoinSet::new();
    // And what a recording says; kept separate so releasing the terminal for `$EDITOR`
    // can drain recordings without disturbing playback.
    let (record_news, mut record_back) = tokio::sync::mpsc::unbounded_channel();
    let mut recorders = rt::JoinSet::new();
    // So do the programs that transcribe and translate, and what they wrote.
    let (note_news, mut note_back) = tokio::sync::mpsc::unbounded_channel();
    let mut note_programs = rt::JoinSet::new();
    // The same for the summary command of "catch up".
    let (summary_news, mut summary_back) = tokio::sync::mpsc::unbounded_channel();
    let mut summaries = rt::JoinSet::new();
    // And how the looks at attached videos, and their conversions, go.
    let (video_news, mut video_back) = tokio::sync::mpsc::unbounded_channel();
    let mut conversions = rt::JoinSet::new();
    // Temporary WAV files created off-thread for audio transcription.
    let (wav_news, mut wav_back) = tokio::sync::mpsc::unbounded_channel();
    let mut wav_tasks = rt::JoinSet::new();
    // Background filesystem queries (`/upload`, avatar fields, key file stat checks) run on
    // dedicated detached `std::thread`s capped globally so a stale NFS/SSHFS mount cannot
    // starve Tokio's blocking pool (SQLite / `$EDITOR` / image decoding) or runtime shutdown.
    let (fs_news, mut fs_back) = tokio::sync::mpsc::unbounded_channel();
    let fs_runner = fs_runner::FsRunner::new(fs_news);
    // Asynchronous load/remove tasks for `pending-drafts.json` so a hung data folder
    // never stalls terminal input or drawing after `LoggedIn`.
    let mut drafts_io = PendingDraftsIo::new(paths.pending_drafts_file());
    // Worker handle, event receiver, `$EDITOR`-held events, and bounded restart budget.
    let mut worker = WorkerLoopState {
        alive: matrix_events.is_some(),
        matrix,
        events: matrix_events,
        held: external_editor::HeldEvents::default(),
        budget: WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    // The frames of pictures that play go out between the draws.
    let mut pace = motion::Pace::new(crate::portal::in_ssh_session());
    // Coalesced input events paused mid-batch while a single-slot shell hand-off runs.
    let mut pending_input: VecDeque<CrosstermEvent> = VecDeque::new();

    // The Enter that started the app in the shell may still be down.
    app.enter_may_be_down();
    // An error ends the loop, not the function: what runs after it (players stopped,
    // the worker shut down cleanly) runs for an error too, and the error is returned
    // then. Returned at once, it dropped the runtime under the worker, whose store
    // write in flight was cancelled; matrix-sdk-sqlite panics over that. A panic ends
    // the app, but not before the draft is saved (see `save_draft_after_panic`).
    let outcome = catching_panic(async {
        while !app.should_quit() {
            if !demo {
                drafts_io.start_requested(&mut app, worker.held.peek());
            }
            if !demo && app.take_worker_restart_request() && !worker.alive {
                worker.budget.reset();
                let _ = worker.try_respawn(paths, config.secret_store, &mut app, Instant::now());
            }
            // What the app asked of the desktop, as soon as it asked.
            if let Some(cleared) = carry_out(
                app.take_os_requests(),
                &notify_icons,
                &paths.crash_note_file(),
            ) {
                app.finish_clear_crash_note(cleared);
            }
            if app.suspend_requested {
                app.suspend_requested = false;
                // What played or recorded was told to stop: wait for them to end, and abort
                // any that outlive the grace so no child process group stays alive across
                // SIGTSTP (they are not stopped with the terminal).
                let _ = drain_or_abort(&mut players, Duration::from_secs(1)).await;
                if !drain_or_abort(&mut recorders, Duration::from_secs(2)).await {
                    app.cancel_recording();
                }
                // The terminal frees its copies of the pictures now, in case we are
                // never resumed; they are sent again when drawn.
                flush_images(&mut app, terminal.backend_mut());
                // Every other program (converting a video, transcribing, a summary) is not
                // given up: it stops with us and goes on when we are back.
                crate::child::hold_programs(true);
                let suspended = suspend(&mut terminal);
                crate::child::hold_programs(false);
                suspended?;
                app.terminal_is_back();
                app.mark_dirty();
            }
            if let Some(request) = app.take_editor_request() {
                // A running recording was told to stop when the editor was requested; wait
                // for it to finish (or kill it) before giving the terminal to the editor.
                if !drain_or_abort(&mut recorders, Duration::from_secs(2)).await {
                    app.cancel_recording();
                }
                // As for Ctrl-Z: the terminal frees its copies of the pictures now.
                flush_images(&mut app, terminal.backend_mut());
                // Its reader thread would take the keys meant for the editor: the stream
                // is dropped, and a new one is read from once we are back.
                pending_input.clear();
                drop(std::mem::replace(&mut events, input::TerminalInput::new()));
                rt::sleep(Duration::from_millis(50)).await;
                absorb_reader_wake();
                release();
                // The file goes into a folder of its own in the profile's private folder
                // (swept at start and at the end), with what the editor puts beside it.
                let dir = paths.compose_dir();
                // What is too long to take is kept with the profile's data, not there.
                let keep_in = paths.kept_edits_dir();
                let editor = crate::editor::Editor::default();
                let runner = editor.clone();
                // A blocking child: the worker, a task of its own, goes on syncing; what it
                // says meanwhile is held, each snapshot once, and handled when we are back.
                let task = tokio::task::spawn_blocking(move || {
                    crate::editor::edit_keeping(&request, &dir, &keep_in, |argv, file| {
                        runner.run(argv, file)
                    })
                });
                // Told to end meanwhile (a logout, the terminal window closed), the app
                // tells the editor and ends after it.
                let asked = async {
                    tokio::select! {
                        _ = sigterm.recv() => libc::SIGTERM,
                        _ = sighup.recv() => libc::SIGHUP,
                    }
                };
                let (outcome, asked_to_end) = external_editor::hold_events_while(
                    external_editor::end_on_signal(
                        task,
                        &editor,
                        asked,
                        external_editor::EDITOR_GRACE,
                    ),
                    worker.events.as_mut(),
                    &mut worker.held,
                )
                .await;
                let (outcome, kept) = outcome.unwrap_or((
                    crate::editor::Outcome::Failed(crate::editor::Failure::Launch),
                    None,
                ));
                let ends = external_editor::back_from_editor(
                    &mut app,
                    (outcome, kept.as_ref()),
                    asked_to_end,
                    || {
                        absorb_reader_wake();
                        resume(&mut terminal)
                    },
                )?;
                if ends {
                    continue;
                }
            }
            if let Some(request) = app.take_paste_request() {
                // Messages and keys are handled meanwhile: the tool may take its time (up to
                // its limit). The picture goes into the profile's private folder, swept at
                // start and at the end.
                let dir = paths.compose_dir();
                let back = pasted.clone();
                rt::spawn(async move {
                    let id = request.id;
                    let result = crate::clipboard::paste(request, dir).await;
                    // Nobody to take it only once the app has ended: then the picture's
                    // file is removed as the answer is dropped.
                    let _ = back.send(crate::clipboard::Done { id, result });
                });
            }
            if let Some(mut request) = app.take_audio_start() {
                name_socket(&mut request, &paths.audio_dir());
                // A task on the async threads, which live as long as the app: the player is
                // started from there (see `child::group`).
                let id = request.id;
                let news = player_news.clone();
                let news_fail = player_news.clone();
                players.spawn(spawn_guarded_shell_child(
                    "shell::player",
                    crate::audio::run(request, news),
                    news_fail,
                    move || crate::audio::PlayerUpdate {
                        id,
                        event: crate::audio::PlayerEvent::Ended(crate::audio::End::Failed),
                    },
                ));
            }
            if let Some(request) = app.take_record_start() {
                // As the players: the programs are tied to the thread that starts them.
                let id = request.id;
                let news = record_news.clone();
                let news_fail = record_news.clone();
                recorders.spawn(spawn_guarded_shell_child(
                    "shell::recorder",
                    crate::audio::record::run(request, news),
                    news_fail,
                    move || crate::audio::record::RecordUpdate {
                        id,
                        event: crate::audio::record::RecordEvent::Failed(
                            crate::audio::record::Failure::Unexpected,
                        ),
                    },
                ));
            }
            reap_shell_join_set("shell::player", &mut players);
            reap_shell_join_set("shell::recorder", &mut recorders);
            // A transcription's converted sound gets its file next to the fetched one,
            // created off the UI thread so a slow runtime directory never stalls input.
            for request in app.take_wav_requests() {
                spawn_wav_temp_file(request, wav_news.clone(), &mut wav_tasks);
            }
            reap_shell_join_set("shell::wav_temp", &mut wav_tasks);
            for query in app.take_fs_queries() {
                fs_runner.submit(query);
            }
            for request in app.take_note_starts() {
                let id = request.id;
                let news = note_news.clone();
                let news_fail = note_news.clone();
                note_programs.spawn(spawn_guarded_shell_child(
                    "shell::note",
                    crate::textcmd::run(request, news),
                    news_fail,
                    move || crate::textcmd::Done {
                        id,
                        result: Err(crate::textcmd::Failure::Unexpected),
                    },
                ));
            }
            reap_shell_join_set("shell::note", &mut note_programs);
            if let Some(request) = app.take_summary_start() {
                let id = request.id;
                let news = summary_news.clone();
                let news_fail = summary_news.clone();
                summaries.spawn(spawn_guarded_shell_child(
                    "shell::summary",
                    crate::catchup::run(request, news),
                    news_fail,
                    move || crate::catchup::Done {
                        id,
                        outcome: crate::catchup::Outcome::Failed(crate::catchup::Failure::Exit),
                    },
                ));
            }
            reap_shell_join_set("shell::summary", &mut summaries);
            for request in app.take_transcode_starts() {
                // As the players: ffmpeg is tied to the thread that starts it. The
                // converted video goes into the profile's own folder, on disk.
                let dir = paths.video_dir();
                let id = request.id;
                let news = video_news.clone();
                let news_fail = video_news.clone();
                conversions.spawn(spawn_guarded_shell_child(
                    "shell::transcode",
                    crate::transcode::run(request, dir, news),
                    news_fail,
                    move || crate::transcode::Update {
                        id,
                        event: crate::transcode::Event::Failed,
                    },
                ));
            }
            reap_shell_join_set("shell::transcode", &mut conversions);
            set_mouse(app.mouse_on())?;
            set_window_title(app.window_title_on())?;
            if app.take_repaint() {
                // As after a resize: pictures are sent again with the fresh screen.
                app.images.forget_encoded();
                clear(&mut terminal)?;
                app.mark_dirty();
            }
            // A recovery key goes this way too: wiped once it is written.
            if let Some(text) = app.take_pending_copy() {
                copy_to_clipboard(&text)?;
            }
            let ready = app.take_notices_with_icons();
            // The icon files are written for the session they are made in: a job
            // still waiting when the session ends writes none.
            let icon_cache = Some((Arc::clone(&notify_icons), notify_icons.epoch()));
            for (notice, icon) in &ready.items {
                crate::notify::show(
                    ready.mode,
                    notice,
                    ready.preview,
                    icon,
                    icon_cache.clone(),
                    Some(&notice_clicks),
                );
            }
            for (notice, icon) in &ready.reminders {
                crate::notify::show_reminder(
                    ready.mode,
                    notice,
                    ready.preview,
                    icon,
                    icon_cache.clone(),
                    Some(&notice_clicks),
                );
            }
            if app.take_dirty() {
                draw_frame(&mut terminal, &mut app)?;
            }
            if !pending_input.is_empty() {
                apply_input_queue(&mut pending_input, &mut app);
                continue;
            }
            let may_hear = worker.may_hear(&app);
            tokio::select! {
                batch = events.next_batch() => {
                    apply_input_batch(batch.events, &mut pending_input, &mut app);
                    match batch.end {
                        None => {}
                        Some(InputEnd::Closed) => break,
                        Some(InputEnd::Failed(err)) => return Err(err.into()),
                    }
                }
                event = external_editor::next_matrix_event(
                    &mut worker.held,
                    worker.events.as_mut(),
                ), if may_hear => match event {
                    Some(event) => match drain_matrix_events(
                        event,
                        &mut worker.held,
                        worker.events.as_mut(),
                        &mut app,
                        MATRIX_BATCH,
                    ) {
                        None => {}
                        Some(WorkerStop::Crashed) => {
                            worker.on_crash(paths, &mut app, Instant::now());
                        }
                        Some(WorkerStop::NeedsRestart) => {
                            worker.on_needs_restart(&mut app);
                        }
                    },
                    None => worker.on_crash(paths, &mut app, Instant::now()),
                },
                () = rt::until(worker.restart_at), if !demo => {
                    let _ = worker.try_respawn(
                        paths,
                        config.secret_store,
                        &mut app,
                        Instant::now(),
                    );
                }
                Some(click) = clicked.recv() => app.on_matrix(MatrixEvent::NoticeClicked {
                    room_id: click.room_id,
                    event: click.event,
                }),
                Some(done) = pasted_back.recv() => app.finish_paste(done),
                Some(update) = player_back.recv() => app.on_audio(update),
                Some(done) = note_back.recv() => app.on_note_done(done),
                Some(done) = summary_back.recv() => app.on_summary(done),
                Some(update) = video_back.recv() => app.on_transcode(update),
                Some(update) = record_back.recv() => app.on_recording(update),
                Some((request, wav)) = wav_back.recv() => app.on_wav_file(request, wav),
                Some(reply) = fs_back.recv() => app.on_fs_reply(reply),
                Some(loaded) = drafts_io.loaded.recv() => drafts_io.on_loaded(&mut app, loaded),
                // The next change of the file starts at the top of the loop.
                Some(_) = drafts_io.change.join_next() => {}
                _ = theme_watch.changed() => app.reload_theme(),
                scheme = scheme_watch.changed() => app.on_color_scheme(scheme),
                Some(done) = encoded_images.recv() => app.on_image_encoded(done),
                () = rt::until(pace.due(terminal.backend(), &app.images)) => {
                    pace.turn(terminal.backend_mut(), &mut app.images, motion::writable)?;
                }
                // Progressive image-encode budget (or overwritten emoji) requested another
                // frame: yield briefly to input events, then paint without waiting 250 ms.
                () = rt::sleep(PROGRESSIVE_DRAW_WAIT), if app.dirty => {}
                _ = rt::until(app.fs_query_deadline()) => {
                    fs_runner.promote_expired();
                    app.tick_fs_queries();
                }
                _ = rt::until(app.search_deadline()) => app.tick_searches(),
                _ = tick.tick() => app.on_tick(),
                _ = tokio::signal::ctrl_c() => app.quit(),
                _ = sigterm.recv() => app.quit(),
                _ = sighup.recv() => app.quit(),
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(panic) => {
            save_draft_after_panic(&mut app, worker.matrix.as_ref(), PANIC_SAVE_WAIT).await;
            std::panic::resume_unwind(panic);
        }
    };
    flush_images(&mut app, terminal.backend_mut());
    // What plays stops with the app, and its file goes; a player that does not end in
    // time is killed as its task is dropped.
    app.stop_audio();
    // So do the programs that transcribe and translate, and a recording.
    app.stop_notes();
    app.cancel_recording();
    // And a conversion: ffmpeg is killed, its file removed.
    app.stop_conversions();
    let stopped = async {
        while players.join_next().await.is_some() {}
        while recorders.join_next().await.is_some() {}
        while note_programs.join_next().await.is_some() {}
        while conversions.join_next().await.is_some() {}
    };
    let _ = rt::timeout(Duration::from_secs(2), stopped).await;
    drop(players);
    drop(recorders);
    drop(note_programs);
    drop(conversions);
    // A summary command that still runs is killed as its task is dropped.
    drop(summaries);
    finish_drafts_and_worker_at_quit(
        &mut app,
        worker,
        drafts_io,
        &paths.pending_drafts_file(),
        demo,
    )
    .await;
    drop(app);
    crate::audio::remove_leftovers(&paths.audio_dir());
    crate::transcode::remove_leftovers(&paths.video_dir());
    crate::clipboard::remove_leftovers(&paths.compose_dir());
    crate::editor::remove_leftovers(&paths.compose_dir());
    outcome
}
