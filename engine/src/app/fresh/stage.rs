//! An app with what is around it, all of it made up: the worker, whose commands are taken and whose
//! events are the samples; the shell, which takes what it is asked to do; the storage and the
//! clock. And the ways through a session: a login, whatever is typed or heard, and its end.

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::Look;
use crate::action::Action;
use crate::app::App;
use crate::app::samples::{self, Asked};
use crate::files::{Picked, PickedFile, Source};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    BigUploadState, BigUploadUpdate, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, SyncStatus,
};
use crate::modal::{Modal, Setting};
use crate::platform::Platform;
use crate::storage::MemStorage;
use crate::time::given::GivenClock;
use crate::ui;
use crate::upload::tests::Scratch;

/// An app with what is around it.
pub(super) struct Stage {
    pub(super) app: App,
    worker: UnboundedReceiver<MatrixCmd>,
    /// What the worker was told, oldest first.
    pub(super) told: Vec<MatrixCmd>,
    storage: MemStorage,
    /// The shell takes nothing: it is still at what it was asked before.
    pub(super) shell_is_busy: bool,
    pub(super) clock: Rc<GivenClock>,
}

impl Stage {
    /// The app as it starts with a worker, at its login screen.
    pub(super) fn start(platform: Platform, clock: &Rc<GivenClock>) -> Self {
        let storage = MemStorage::default();
        let (handle, worker) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &App::demo_config(),
            Box::new(storage.clone()),
            Box::new(crate::probes::NothingHere),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.bookmarks.stored = true;
        app.keep_notes_stored(std::path::PathBuf::new());
        app.set_async_fs_queries(true);
        if platform.is_browser() {
            app.set_platform(platform);
            app.set_audio_formats(crate::audio::Formats::ALL);
            app.set_video_formats(crate::video::Formats::ALL);
            app.set_push_support(crate::push::Support::Supported, "en");
            app.set_voice_recording_supported(true);
            app.set_picture_animations(true);
            app.on_notification_permission(crate::notify::NotificationPermission::Granted);
            app.record_voice = true;
            app.set_browser_metrics(8.0, 16.0, 1.0, (800.0, 480.0));
        }
        let mut stage = Self::of(app, worker, storage, clock);
        stage.hear(MatrixEvent::NeedLogin { reason: None });
        stage
    }

    /// An app that is under way.
    pub(super) fn of(
        app: App,
        worker: UnboundedReceiver<MatrixCmd>,
        storage: MemStorage,
        clock: &Rc<GivenClock>,
    ) -> Self {
        Self {
            app,
            worker,
            told: Vec::new(),
            storage,
            shell_is_busy: false,
            clock: Rc::clone(clock),
        }
    }

    pub(super) fn press(&mut self, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.app.on_event(InputEvent::Key(key));
    }

    pub(super) fn hear(&mut self, event: MatrixEvent) {
        self.app.on_matrix(event);
        self.turn();
    }

    /// The worker takes its commands, and the shell what it is asked to do, before it hears
    /// of anything else.
    pub(super) fn turn(&mut self) {
        while let Ok(command) = self.worker.try_recv() {
            self.told.push(command);
        }
        if self.shell_is_busy {
            return;
        }
        let app = &mut self.app;
        app.take_os_requests();
        app.take_editor_request();
        app.take_paste_request();
        app.take_pending_copy();
        app.take_fs_queries();
        app.take_window_title();
        app.take_field_stale();
        app.take_repaint();
        app.images.take_redraw();
        app.take_dirty();
        app.take_notices_with_icons();
        // (Where the user wants no notices, the pictures are asked for with the next tick.)
        app.send_avatar_requests();
        app.take_worker_restart_request();
        app.take_pending_drafts_load_user();
        app.take_pending_drafts_remove_request();
        app.take_note_starts();
        app.take_wav_requests();
        app.take_audio_start();
        app.take_record_start();
        app.take_transcode_starts();
        app.take_summary_start();
        app.suspend_requested = false;
    }

    pub(super) fn draw(&mut self) {
        self.draw_at(100, 30);
    }

    pub(super) fn draw_at(&mut self, width: u16, height: u16) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| ui::draw(frame, &mut self.app))
            .unwrap();
        self.turn();
    }

    pub(super) fn samples(&mut self, make: fn(&Asked) -> Vec<MatrixEvent>) {
        let made = make(&Asked {
            app: &self.app,
            commands: &self.told,
        });
        for event in made {
            self.hear(event);
        }
    }

    /// `user` logs in, and the worker tells of one room.
    pub(super) fn log_in(&mut self, user: &str, room: &str) {
        self.hear(MatrixEvent::NewLogin);
        self.hear(MatrixEvent::LoggedIn {
            user_id: user.to_owned(),
        });
        self.hear(MatrixEvent::Rooms(vec![samples::room(
            room,
            "Lunch",
            RoomCategory::Room,
        )]));
        self.hear(MatrixEvent::Sync(SyncStatus::Synced));
        self.hear(MatrixEvent::CaughtUp);
        self.hear(MatrixEvent::Timeline {
            room_id: room.to_owned(),
            generation: self.app.generation,
            messages: samples::messages(),
            reached_start: false,
            detached: None,
        });
        self.draw();
    }

    /// Every sample but those that begin or end a session.
    pub(super) fn answers(&mut self) {
        for (_, make) in samples::EVENTS {
            let made = make(&Asked {
                app: &self.app,
                commands: &self.told,
            });
            for event in made {
                let boundary = crate::shell::held_events::HeldEvents::is_session_boundary(&event)
                    || matches!(event, MatrixEvent::WorkerCrashing | MatrixEvent::NewLogin);
                if !boundary {
                    self.hear(event);
                }
            }
        }
        self.draw();
    }

    /// A video from the disk waits in the composer, and is looked at.
    pub(super) fn a_video(&mut self) -> Scratch {
        let dir = folder();
        let path = dir.file("film.mov", &[1, 2, 3]);
        self.app
            .on_files(vec![Picked::Read(Source::Path(path.clone()))]);
        let scope = self.app.attach_scope().unwrap();
        self.app.look_at_video(&scope, path, "film.mov".to_owned());
        dir
    }

    /// Sent together: a file that the browser holds, and one that waits until that is sent.
    pub(super) fn a_big_file_and_one_behind_it(&mut self) {
        let big = PickedFile::from_bytes("film.mp4", "video/mp4", vec![1; 1000]);
        self.app
            .on_files(vec![Picked::Read(Source::Picked(big)), small("notes.txt")]);
        self.app.perform(Action::Send);
        self.turn();
    }

    pub(super) fn the_big_file_is_sent(&mut self) {
        self.hear(MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 1,
            attempt: 1,
            state: BigUploadState::Sent,
        }));
    }

    /// The shell starts another worker for one that is gone.
    pub(super) fn next_worker(&mut self) {
        let (handle, worker) = MatrixHandle::for_test();
        self.worker = worker;
        self.app.attach_worker(handle);
    }

    /// Whether the same is kept in the storage as in that of `new`: what is not is told by its
    /// name there.
    pub(super) fn kept_as_in(&self, new: &Self, look: &mut Look) {
        let (old, new) = (self.storage.contents(), new.storage.contents());
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) {
                look.differ.insert(format!("storage: {name}"), "kept there");
            }
        }
    }

    /// The session ends; `false` where the user cannot log out as things are.
    pub(super) fn end(&mut self, end: End) -> bool {
        if self.app.matrix.is_none() || self.app.worker_crashing {
            self.next_worker();
        }
        if end == End::Logout {
            self.app.modal = None;
            self.app.perform(Action::OpenSettings);
            let Some(Modal::Settings(menu)) = &mut self.app.modal else {
                return false;
            };
            let logout = Setting::ALL.iter().position(|it| *it == Setting::Logout);
            menu.selected = logout.unwrap();
            menu.reveal = true;
            self.app.change_setting(Setting::Logout, 0);
            // They read what it asks.
            self.draw();
            self.app.change_setting(Setting::Logout, 0);
            if !self.app.explicit_logout {
                return false;
            }
            self.turn();
            self.hear(MatrixEvent::LoggedOut);
        }
        self.hear(MatrixEvent::NeedLogin { reason: None });
        true
    }
}

/// How long everything takes that is not a wait of its own: no two steps are at one moment,
/// or what was noted in one would look like what is noted in the next.
pub(super) const STEP: Duration = Duration::from_secs(5);

/// How a session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum End {
    /// The user logs out in the settings.
    Logout,
    /// The server does not know the login any more.
    ByTheServer,
}

/// A file as a browser hands it over.
pub(super) fn small(name: &str) -> Picked {
    Picked::Read(Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: vec![1, 2, 3].into(),
        video: None,
        small: None,
    })
}

/// A folder of its own, gone when it is dropped.
pub(super) fn folder() -> Scratch {
    static MADE: AtomicUsize = AtomicUsize::new(0);
    let number = MADE.fetch_add(1, Ordering::Relaxed);
    Scratch::new(&format!("fresh-{number}"))
}
