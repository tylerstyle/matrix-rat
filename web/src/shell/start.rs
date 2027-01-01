//! Making the [`Shell`]: the grid, the app, its worker and the listeners, once per page. What runs
//! before it (the frame check, the font) is in `crate::start`. Also the colours for code, which are
//! fetched when a message first needs them.

use super::grid::GridBackend;
use super::{Failed, OPEN_ROOM_KEY, Shell, Work, run_from};
use crate::drafts_left::DraftsLeft;
use crate::field::{self, GestureFocus};
use crate::keybar::{self, KeyBarMode};
use crate::notify::{self, DeliveryState};
use crate::storage::{BrowserStorage, LocalStore, MemoryStore};
use crate::{
    audio_dom, avatars_dom, backdrop_dom, bitmaps, dom, emoji_dom, field_dom, files_dom, jumbo_dom,
    listen, notify_dom, page, pictures_dom, pointer, push, push_dom, service_worker, video_dom,
    voice_dom,
};
use matrix_rat_engine::engine::{
    App, CursorHint, HeldEvents, MAX_SYNTAX_PACK_BYTES, MatrixEvent, MatrixHandle, NothingHere,
    Paths, Platform, SecretStoreMode, Storage, WorkerOptions, browser_login_offered,
    install_syntaxes, spawn_with, yield_turn,
};
use ratzilla::ratatui::Terminal;
use ratzilla::{CellSized, DomBackend};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

fn failed(kind: &'static str, worker: Option<&MatrixHandle>) -> Failed {
    if let Some(worker) = worker {
        worker.shut_down();
    }
    (kind, worker.cloned())
}

impl Shell {
    /// Builds the app (on the demo's data with `demo`, else with the Matrix worker and
    /// its session), the grid in `#term` and the listeners, and starts the beat and the
    /// first frame.
    pub(crate) fn start(demo: bool) -> Result<Rc<Self>, Failed> {
        let storage: Box<dyn Storage> = match LocalStore::of_page() {
            Some(local) => Box::new(BrowserStorage::new(local)),
            None => {
                dom::log_kind("no storage in this browser: nothing is kept after the page");
                Box::new(BrowserStorage::new(MemoryStore::default()))
            }
        };
        // (The demo is in the same browser as the app, and has nothing to do with its drafts.)
        let drafts_left = (!demo).then(LocalStore::of_page).flatten();
        let drafts_left = drafts_left.map(DraftsLeft::new);
        let mut page_note: Option<&'static str> = None;
        // Settings that cannot be read are set aside, and the page starts with the
        // defaults (crate::storage::load_config).
        let (config, config_note) = crate::storage::load_config(storage.as_ref(), demo);
        if let Some(note) = config_note {
            dom::log_kind("the stored settings could not be read: the defaults are used");
            dom::set_text("bar-note", note);
            page_note = Some(note);
        }
        // The worker and its session (matrix::auth::browser): the stores in IndexedDB,
        // the session in the storage. The browser has no folders: the paths are empty,
        // and nothing of the worker's reads them here.
        let (matrix, events) = if demo {
            (None, None)
        } else {
            let paths = Paths {
                config_dir: PathBuf::new(),
                data_dir: PathBuf::new(),
                log_dir: PathBuf::new(),
                runtime_dir: PathBuf::new(),
                profile: "browser".to_owned(),
            };
            // As the terminal's: the back-pagination queue always, the search history
            // as the setting says. The passphrase's place is the browser's own.
            let options = WorkerOptions::app(SecretStoreMode::default(), config.search_history);
            dom::arm_db_gate();
            let (handle, events) = spawn_with(paths, options);
            (Some(handle), Some(events))
        };
        // The browser's probes find nothing to run, as the engine's `NothingHere`: no
        // player, recorder, editor, programs or desktop. A type of the shell's own
        // could not be one: `Probes` names the engine's own types.
        let worker = matrix.clone();
        let scheme = dom::color_scheme();
        let mut app = App::new_in_scheme(&config, storage, Box::new(NothingHere), matrix, scheme);
        // The browser: once, before the first event. It hides what the browser cannot
        // do (Quit, Suspend, the editor, the players, search everywhere, …) and the
        // settings that mean nothing here, and words the rest for it.
        app.set_platform(Platform::Browser);
        // What the browser says about notifications, asked of nobody: only a tap on
        // "Allow notifications" asks.
        app.on_notification_permission(dom::notification_permission());
        // And what it can do for notifications while the app is closed.
        app.set_push_support(push_dom::support(), &push_dom::language());
        // The browser reports Shift-Enter and every modifier.
        app.set_keyboard_enhanced(true);
        app.set_preview_commit(dom::meta("preview").as_deref());
        if let Some(note) = page_note {
            app.set_page_note(Some(note));
        }
        if demo {
            // The demo, as `matrix-rat --demo`: nothing it changes is written (the
            // configuration and the saved messages are not stored).
            app.add_demo_space();
        } else {
            // What the page before this one left of its drafts, for the login that is to come. (With
            // that it goes from there, also if it cannot be read.)
            let left = drafts_left.as_ref().and_then(DraftsLeft::found);
            if left.is_some_and(|left| !app.keep_what_a_page_left(&left)) {
                dom::log_kind("the drafts that a page left could not be read");
            }
            app.set_config_stored(true);
            if let Some(room_id) = dom::session_get(OPEN_ROOM_KEY) {
                app.set_reopen_room(room_id);
            }
            // Read when a session is up: whose list it is must be known first.
            app.set_saved_stored(true);
            let (crash_note, remove_corrupt) = page::classify_stored_crash_note(dom::local_get(
                matrix_rat_engine::engine::crash::STORAGE_KEY,
            ));
            if remove_corrupt {
                let _ = dom::local_remove(matrix_rat_engine::engine::crash::STORAGE_KEY);
            }
            app.set_crash_note(crash_note);
            // Not on a page on plain http elsewhere than this machine: the login
            // screen says so.
            app.set_browser_login_offered(browser_login_offered());
            // A tap on a push's notification opened this page: its room opens once the
            // rooms are there. The address names it only by its tag, keyed with this
            // session's key; it leaves the address at once.
            if let Some(tag) = push::notice_in_hash(&dom::hash()) {
                dom::clean_hash();
                if let Some(key) = notify_dom::existing_notice_key() {
                    app.set_startup_room(Box::new(move |room_id| {
                        notify::room_tag(&key, room_id) == tag
                    }));
                }
            }
            // No `keep_notes_stored`: notes are what the user's own programs wrote, and
            // the browser has none to run.
        }

        let coarse = dom::coarse_pointer();
        let modality = field::PointerModality::new(coarse);
        let keybar_mode = KeyBarMode::parse(dom::local_get(keybar::STORAGE_KEY).as_deref());
        let bar_visible = keybar_mode.visible(coarse);
        app.set_coarse_pointer(coarse);
        app.set_key_bar(bar_visible);
        app.set_picture_animations(true);
        app.set_browser_animation_limit(bitmaps::browser_anim_file_limit(coarse));
        app.set_reduced_motion(dom::prefers_reduced_motion());
        let mut initial_bitmaps = bitmaps::BitmapStore::default();
        let _ = initial_bitmaps.set_anim_limits(coarse);
        let field = field_dom::TextField::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        field.update_visibility(modality, keybar_mode == KeyBarMode::Never);
        // Pin `body` to `visualViewport` and apply initial `--mr-font-size` BEFORE
        // `DomBackend::new_by_id("term")`, so ratzilla measures `#term` at the right
        // visual-viewport, font size, and text-field height on startup and on every resize
        // (docs/developers/WEB-PHASE-2.md §3).
        let initial_text_size = app.text_size();
        dom::apply_text_size(initial_text_size);
        let viewport_watch =
            listen::install_viewport().map_err(|kind| failed(kind, worker.as_ref()))?;
        dom::show_bar(false);

        let backend = DomBackend::new_by_id("term")
            .map_err(|_| failed("the grid could not be made", worker.as_ref()))?;
        let initial_cell = backend.cell_size_css_px();
        dom::sync_grid_metrics(initial_cell.0, initial_cell.1);
        app.set_browser_metrics(
            initial_cell.0,
            initial_cell.1,
            dom::device_pixel_ratio(),
            dom::viewport_css_px(),
        );
        let terminal = Terminal::new(GridBackend::new(backend))
            .map_err(|_| failed("the grid could not be made", worker.as_ref()))?;
        let files = files_dom::Files::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let avatars =
            avatars_dom::AvatarLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let backdrop =
            backdrop_dom::BackdropLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let jumbo = jumbo_dom::JumboLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let pictures =
            pictures_dom::PictureLayer::new().map_err(|kind| failed(kind, worker.as_ref()))?;
        let mut initial_hw = field::HardwareKeyboard::default();
        if let Some(viewport) = dom::window().and_then(|w| w.visual_viewport()) {
            let m = dom::visual_viewport_metrics(&viewport);
            initial_hw.observe_viewport(m.width, m.height, m.scale);
        }
        let initial_room_id = app.open_room_id().map(str::to_owned);
        // The page plays voice and audio messages itself, the kinds its element says.
        let audio = audio_dom::AudioOut::new();
        match &audio {
            Some(out) => app.set_audio_formats(out.formats()),
            None => dom::log_kind("no audio element in this browser: sounds are not played"),
        }
        // The page plays video messages in its static `#video-overlay` `<video>` element.
        let video = video_dom::VideoOut::new();
        match &video {
            Some(out) => app.set_video_formats(out.formats()),
            None => dom::log_kind("no video element in this page: videos are not played"),
        }
        let emoji = emoji_dom::EmojiOverlay::new();
        // Feature probe only: never calls `getUserMedia`.
        app.set_voice_recording_supported(voice_dom::is_supported());
        let shell = Rc::new(Self {
            app: RefCell::new(app),
            terminal: RefCell::new(terminal),
            cursor_el: RefCell::new(None),
            cell_metrics: Cell::new(Some(initial_cell)),
            cached_grid: Cell::new(None),
            field_place: Cell::new(None),
            last_cursor: Cell::new(CursorHint::Default),
            last_hover_cell: Cell::new(None),
            pointer_held: Cell::new(false),
            queue: RefCell::new(VecDeque::new()),
            busy: Cell::new(false),
            frame_asked: Cell::new(false),
            raf_id: Cell::new(None),
            use_close_watcher: dom::has_close_watcher(),
            close_watcher: RefCell::new(None),
            close_watcher_seq: Cell::new(0),
            close_watcher_failed: Cell::new(false),
            overlay_history: Cell::new(page::OverlayHistory::default()),
            grid_draw_needed: Cell::new(false),
            viewer_repaint_pending: Cell::new(false),
            on_frame: OnceCell::new(),
            told: Cell::new(None),
            title_on: Cell::new(false),
            theme_rev: Cell::new(None),
            color_scheme: Cell::new(scheme),
            scheme_changed: Cell::new(false),
            default_colors: Cell::new(((255, 255, 255), (0, 0, 0))),
            armed: Cell::new(None),
            keybar_mode,
            pointer_modality: Cell::new(modality),
            hardware_keyboard: Cell::new(initial_hw),
            demo,
            closed: Cell::new(false),
            draft_refused: Rc::default(),
            drafts_left,
            by_itself: Cell::new(true),
            storage_kept: Cell::new(false),
            worker,
            files,
            notify: RefCell::new(DeliveryState::default()),
            notify_dom: RefCell::new(notify_dom::NotifyDom::default()),
            last_open_room: RefCell::new(None),
            last_room_id: RefCell::new(initial_room_id),
            field,
            avatars: RefCell::new(avatars),
            backdrop: RefCell::new(backdrop),
            jumbo: RefCell::new(jumbo),
            pictures: RefCell::new(pictures),
            viewer_open: Cell::new(false),
            last_viewer_id: Cell::new(None),
            last_viewer_gen: Cell::new(None),
            viewer_zoom: RefCell::new(pointer::ViewerZoom::default()),
            text_size: Cell::new(initial_text_size),
            glide: RefCell::new(pointer::ScrollGlide::default()),
            bar_hold: Cell::new(None),
            bitmaps: RefCell::new(initial_bitmaps),
            decode_queue: RefCell::new(bitmaps::DecodeQueue::default()),
            avatar_downscale_queue: RefCell::new(bitmaps::AvatarDownscaleQueue::default()),
            dpr_watch: listen::DprWatch::default(),
            lifecycle_watch: listen::LifecycleWatch::default(),
            motion_watch: listen::MotionWatch::default(),
            document_hidden: Cell::new(dom::document_hidden()),
            window_focused: Cell::new(dom::has_document_focus()),
            viewport_watch,
            badge: Cell::new(page::BadgeSync::default()),
            sync_nudge: Cell::new(page::SyncNudgeGate::default()),
            audio: RefCell::new(audio.map(Rc::new)),
            video,
            video_interactive: Cell::new(false),
            emoji,
            voice: voice_dom::VoiceRecorder::default(),
            syntaxes_state: Cell::new(page::SyntaxFetchState::Idle),
        });
        shell.sync_theme();
        shell.sync_field(GestureFocus::None, true);
        {
            let weak_load = Rc::downgrade(&shell);
            let weak_err = Rc::downgrade(&shell);
            let mut avatars = shell.avatars.borrow_mut();
            avatars.set_on_load(Rc::new(move |id| {
                run_from(&weak_load, Work::AvatarImageLoaded(id));
            }));
            avatars.set_on_error(Rc::new(move |id| {
                run_from(&weak_err, Work::AvatarImageFailed(id));
            }));
        }
        {
            let weak_anim_err = Rc::downgrade(&shell);
            shell
                .pictures
                .borrow_mut()
                .set_on_anim_error(Rc::new(move |anim_id| {
                    run_from(&weak_anim_err, Work::AnimLoadFailed(anim_id));
                }));
        }
        let weak = Rc::downgrade(&shell);
        let _ = shell.on_frame.set(Closure::new(move |now_ms: f64| {
            if let Some(shell) = weak.upgrade() {
                shell.frame(now_ms);
            }
        }));
        if let Err(kind) = listen::install(&shell) {
            // The listeners installed already hold it, and do nothing more.
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        if let Err(kind) = shell.lifecycle_watch.install(&shell) {
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        if let Err(kind) = shell.motion_watch.install(&shell) {
            shell.closed.set(true);
            return Err(failed(kind, shell.worker.as_ref()));
        }
        audio_dom::AudioOut::install(&shell);
        video_dom::VideoOut::install(&shell);
        emoji_dom::EmojiOverlay::install(&shell);
        if shell.audio().is_some() || shell.video().is_some() {
            shell.install_media_session();
        }
        if let Some(mut events) = events {
            // What the worker says goes to the app some at a time (`run_matrix_batch`), with a
            // turn of the browser's between two goes, so that frames and taps come through.
            let weak = Rc::downgrade(&shell);
            let draft_refused = shell.draft_refused.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let mut held = HeldEvents::default();
                loop {
                    if held.is_empty() {
                        let Some(first) = events.recv().await else {
                            if let Some(shell) = weak.upgrade()
                                && !shell.stopped()
                            {
                                shell.stop("matrix-rat stopped unexpectedly.");
                            }
                            return;
                        };
                        held.push(first);
                    }
                    held.take_from(&mut events, page::MATRIX_BATCH.taken);
                    let Some(shell) = weak.upgrade() else {
                        return;
                    };
                    let runs = shell.run_matrix_batch(&mut held);
                    drop(shell);
                    if !runs {
                        // The app hears no more. Whether the store took the last draft still
                        // counts, until the worker has ended (`lock::load_again`).
                        loop {
                            let event = match held.pop() {
                                Some(event) => Some(event),
                                None => events.recv().await,
                            };
                            match event {
                                Some(MatrixEvent::DraftNotSaved { .. }) => draft_refused.set(true),
                                Some(_) => {}
                                None => return,
                            }
                        }
                    }
                    if !held.is_empty() {
                        yield_turn().await;
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&shell);
            let current = service_worker::set_listener(Some(Box::new(move |banner| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_update_prompt(banner);
                }
            })));
            if let Ok(mut app) = shell.app.try_borrow_mut() {
                app.set_update_banner(current);
            }
        }
        shell.beat();
        shell.ask_frame();
        #[cfg(feature = "bench-pictures")]
        crate::bench::register(&shell);
        Ok(shell)
    }

    /// Lazily fetches and installs `syntaxes-<hash>.packdump` once on the first
    /// highlightable code block (verified by SHA-384 SRI, cached offline by `sw.js`
    /// afterwards). Leaves code blocks cleanly plain if the browser is offline and stops
    /// permanently on non-network failures (bad status, oversized body, or decode error).
    pub(super) fn maybe_fetch_syntaxes(self: &Rc<Self>) {
        if self.stopped() || self.syntaxes_state.get() != page::SyntaxFetchState::Idle {
            return;
        }
        let Some(meta) = dom::meta("syntaxes") else {
            return;
        };
        let Some((path, integrity)) = page::parse_syntaxes_meta(&meta) else {
            return;
        };
        let path = path.to_owned();
        let integrity = integrity.to_owned();
        self.syntaxes_state.set(page::SyntaxFetchState::Loading);
        let weak = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = match fetch_syntaxes_bytes(&path, &integrity).await {
                Ok(bytes) if install_syntaxes(&bytes).is_ok() => {
                    page::SyntaxFetchOutcome::Installed
                }
                Ok(_) => page::SyntaxFetchOutcome::InvalidResponse,
                Err(outcome) => outcome,
            };
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if shell.stopped() {
                return;
            }
            let next = page::syntax_state_after_fetch(outcome);
            shell.syntaxes_state.set(next);
            match next {
                page::SyntaxFetchState::Loaded => shell.run(Work::SyntaxesLoaded),
                page::SyntaxFetchState::FailedPermanent => {
                    dom::log_kind("the syntax pack could not be loaded");
                }
                page::SyntaxFetchState::FailedOffline
                | page::SyntaxFetchState::Idle
                | page::SyntaxFetchState::Loading => {}
            }
        });
    }
}

async fn fetch_syntaxes_bytes(
    path: &str,
    integrity: &str,
) -> Result<Vec<u8>, page::SyntaxFetchOutcome> {
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, RequestMode, RequestRedirect, Response};

    let window = dom::window().ok_or(page::SyntaxFetchOutcome::InvalidResponse)?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_integrity(integrity);
    init.set_mode(RequestMode::SameOrigin);
    init.set_redirect(RequestRedirect::Error);
    let request = Request::new_with_str_and_init(path, &init)
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    let value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| page::SyntaxFetchOutcome::NetworkError)?;
    let response: Response = value
        .dyn_into()
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    if !response.ok() || response.redirected() {
        return Err(page::SyntaxFetchOutcome::InvalidResponse);
    }
    let buf_promise = response
        .array_buffer()
        .map_err(|_| page::SyntaxFetchOutcome::InvalidResponse)?;
    let buf = JsFuture::from(buf_promise)
        .await
        .map_err(|_| page::SyntaxFetchOutcome::NetworkError)?;
    let bytes = js_sys::Uint8Array::new(&buf);
    if bytes.length() == 0 || (bytes.length() as usize) > MAX_SYNTAX_PACK_BYTES {
        return Err(page::SyntaxFetchOutcome::InvalidResponse);
    }
    Ok(bytes.to_vec())
}
