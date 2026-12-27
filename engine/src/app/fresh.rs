//! After a session has ended the app is as good as a new one.
//!
//! An app is filled with what a session can leave: every window (`app::inventory`), every
//! action of the key bindings, every event a worker sends (`app::samples`), and the runs of
//! `app::random`. Then the session ends, by the user's logout or by the server, and the app
//! is compared, field by field, with one that has just been started; and once more after
//! somebody else has logged in to both.
//!
//! What sees the fields is [`fields!`], a pattern without `..`: a new field of `App`, or of a
//! state listed with it, does not compile here until it is named. A field is compared by its
//! own fields where its type has such a line, else by `==`, else by its `Debug` text or the
//! number of what it holds, which may hide something: where that can matter, the field is
//! reported ([`Look::by_debug`]). A
//! difference is told by its path and its type, never by what is in it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::doctor::Found;
use super::inventory::{Fixture, extra_sweep_fixtures, fixtures};
use super::late_news;
use super::samples::{self, Asked};
use super::thread::Threads;
use super::{App, ComposerView, SidebarState, TimelineState};
use crate::action::Action;
use crate::complete::COMMANDS;
use crate::devices::DevicesState;
use crate::files::{Picked, Source};
use crate::keymap::ACTIONS;
use crate::keywords::KeywordsState;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, SyncStatus};
use crate::modal::Setting;
use crate::platform::Platform;
use crate::saved::SavedState;
use crate::storage::MemStorage;
use crate::time::given::GivenClock;
use crate::ui;
use crate::verify::VerifyState;

/// What was found by comparing two apps.
#[derive(Default)]
pub(crate) struct Look {
    /// Where it looks now.
    at: Vec<&'static str>,
    /// The fields that differ, with their type.
    differ: BTreeMap<String, &'static str>,
    /// The fields told apart only by the `Debug` text or the number of something that is
    /// there in the new app too: what that leaves out is not compared.
    by_debug: BTreeMap<String, &'static str>,
    /// Every field, whatever was found.
    all: BTreeSet<String>,
}

impl Look {
    fn path(&self) -> String {
        self.at.join(".")
    }

    pub(crate) fn field(&mut self, name: &'static str, look: impl FnOnce(&mut Self)) {
        self.at.push(name);
        look(self);
        self.at.pop();
    }

    fn differs<T>(&mut self, differs: bool) {
        self.all.insert(self.path());
        if differs {
            self.differ.insert(self.path(), std::any::type_name::<T>());
        }
    }
}

/// What holds things that have neither `==` nor `Debug`: how many there are.
pub(crate) trait Holds {
    fn count(&self) -> usize;
}

impl<T> Holds for Option<T> {
    fn count(&self) -> usize {
        usize::from(self.is_some())
    }
}

impl<T> Holds for Vec<T> {
    fn count(&self) -> usize {
        self.len()
    }
}

impl<K, V, S> Holds for std::collections::HashMap<K, V, S> {
    fn count(&self) -> usize {
        self.len()
    }
}

/// A state whose fields are looked at one by one ([`fields!`]).
pub(crate) trait Fields {
    fn look(&self, new: &Self, look: &mut Look);
}

/// A field of the app and of the new one. The traits below are tried in their order, by the
/// number of `&` in front of it: the first that its type has is taken.
pub(crate) struct Pair<'a, T>(pub(crate) &'a T, pub(crate) &'a T);

pub(crate) trait ByFields {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByEq {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByDebug {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait ByCount {
    fn compare(&self, look: &mut Look);
}

pub(crate) trait NotAtAll {
    fn compare(&self, look: &mut Look);
}

impl<T: Fields> ByFields for &&&&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        self.0.look(self.1, look);
    }
}

impl<T: PartialEq> ByEq for &&&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        look.differs::<T>(self.0 != self.1);
    }
}

impl<T: Debug> ByDebug for &&Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        let new = format!("{:?}", self.1);
        look.differs::<T>(format!("{:?}", self.0) != new);
        // Nothing hides in what is not there.
        if !["None", "[]", "{}"].contains(&new.as_str()) {
            look.by_debug
                .insert(look.path(), std::any::type_name::<T>());
        }
    }
}

impl<T: Holds> ByCount for &Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        let new = self.1.count();
        look.differs::<T>(self.0.count() != new);
        if new > 0 {
            look.by_debug
                .insert(look.path(), std::any::type_name::<T>());
        }
    }
}

impl<T> NotAtAll for Pair<'_, T> {
    fn compare(&self, look: &mut Look) {
        look.differs::<T>(true);
    }
}

/// Every field of a state, for [`Look`]. It stands where the fields can be seen: here, or in
/// the tests of the file the state is in.
macro_rules! fields {
    ($state:ident { $($(#[$cfg:meta])* $field:ident),+ $(,)? }) => {
        impl $crate::app::fresh::Fields for $state {
            fn look(&self, new: &Self, look: &mut $crate::app::fresh::Look) {
                #[allow(unused_imports, reason = "not every state has a field of each kind")]
                use $crate::app::fresh::{ByCount, ByDebug, ByEq, ByFields, NotAtAll, Pair};
                let Self { $($(#[$cfg])* $field),+ } = self;
                $(
                    $(#[$cfg])*
                    look.field(stringify!($field), |look| {
                        (&&&&&Pair($field, &new.$field)).compare(look);
                    });
                )+
            }
        }
    };
}
pub(crate) use fields;

fields!(App {
    platform,
    browser_login,
    key_bar,
    coarse_pointer,
    key_bar_latch,
    preview_commit,
    update_banner,
    page_note,
    crash_note,
    crash_pill_hidden,
    session_unsaved,
    earlier_stores,
    crash_note_this_run,
    is_demo,
    session_restarting,
    worker_crashing,
    worker_state,
    worker_restarted,
    worker_restart_requested,
    fs_queries,
    modal_gen,
    enter_moved,
    asked,
    clicks,
    pending_pastes,
    next_paste_id,
    rooms,
    active,
    focus,
    sidebar,
    timeline,
    composer,
    compose_mode,
    composer_view,
    help_open,
    help_lines,
    modal,
    matrix,
    sync,
    sync_trouble,
    user_id,
    own_profile,
    user_info_requests,
    recovery_prompted,
    recovery_due,
    generation,
    next_gen,
    auto_opened,
    first_room,
    reopen_room,
    chat_closed,
    esc_closes_chat,
    rooms_bar,
    active_from,
    mention_from,
    room_history,
    window_focused,
    focus_lost_at,
    clock_seen,
    edit_stash,
    typing_sent,
    typing_from,
    keys_went,
    field_taken,
    field_stale,
    field_place,
    typing_notices,
    read_receipts,
    do_not_disturb,
    window_title,
    title_written,
    found,
    read_markers,
    remove_picture_metadata,
    search_history,
    history_run,
    mouse,
    pending_copy,
    notify_mode,
    notify_mode_on,
    notify_auto,
    notification_permission,
    notification_preview,
    count_notices,
    detailed_notices,
    counted_notices,
    room_previews,
    link_previews,
    date_style,
    skin_tone,
    big_emoji,
    animated_images,
    quick_reactions_config,
    today,
    date_clock,
    phone_enter,
    text_size,
    record_voice,
    push,
    doctor_generation,
    previews,
    spaces,
    space,
    space_at,
    space_rooms,
    shown_notices,
    repaint,
    logged_out,
    session_started,
    pending_notices,
    download_dir,
    notification_click_command,
    saving,
    saved,
    confirm_large,
    color_scheme,
    base_theme,
    theme_dark,
    theme_light,
    wanted_theme,
    config_stored,
    config_theme,
    config_theme_dark,
    config_theme_light,
    theme_rev,
    timeline_rev,
    row_cache,
    verify,
    theme,
    theme_names,
    truecolor,
    no_color,
    hits,
    dragging_splitter,
    toast,
    toast_truncated,
    toast_room,
    tell_later,
    screen,
    should_quit,
    suspend_requested,
    editor_request,
    dirty,
    images,
    threads,
    attach,
    big_uploads,
    drafts,
    offline_drafts,
    explicit_logout,
    #[cfg(not(target_family = "wasm"))]
    pending_drafts_load_user,
    #[cfg(not(target_family = "wasm"))]
    pending_drafts_remove_requested,
    unread,
    complete,
    manage,
    replaced,
    keymap,
    search_gen,
    pending_jump,
    pending_date_jump,
    startup_target,
    startup_room,
    startup_missing_since,
    startup_room_wait,
    rooms_received,
    caught_up,
    ignored_users,
    user_search_gen,
    user_search_debounce,
    dir_search_gen,
    dir_search_debounce,
    devices,
    keywords,
    identities,
    bookmarks,
    recent_emoji,
    emotes,
    audio,
    video,
    video_bottom_rows,
    backdrop_dim,
    jumbo,
    overlay_cutouts,
    browser_quick_react,
    notes,
    collect,
    gallery_behind,
    timeline_viewer,
    ringing_call,
    probes,
    os_requests,
    storage,
});

fields!(DevicesState {
    list,
    backup,
    upload,
    watch,
    next_watch,
    next_request,
    retried,
    key_at_work,
    recovery_request,
    recovery_reset,
    recovery_hint,
    key_unconfirmed,
    key_unsaved,
    pending_key,
    pending_dismiss_hint,
    leave_asked,
    leaving_anyway,
    catching,
    catch_request,
    catch_again,
    fetching,
    grant_support,
    grant_asked,
    grant,
});

fields!(KeywordsState {
    watch,
    next_watch,
    next_request,
    demo,
});

fields!(SavedState {
    store,
    clock,
    stored,
    next_request,
    waiting,
    notices,
    confirm,
});

fields!(Found {
    keyboard_enhanced,
    text_sizing,
    placeholders_broken,
    focus_reports,
    image_mode,
    secret_store,
    key_problems,
    ignored_settings,
    config_broken,
});

fields!(SidebarState {
    cursor,
    filter,
    filter_active,
    filter_opened,
    unread_only,
    people_only,
    width,
    hidden,
    scroll,
    reveal_cursor,
});

fields!(TimelineState {
    selected,
    scroll,
    reveal_selected,
    reveal_unread,
    page,
    selected_in_view,
    want_older,
    at_top,
    loading_older,
    older_failed,
    older_failures,
    reached_start,
    older_armed,
    view_full,
    count_at_request,
    empty_batches,
    auto_fill_failed,
    drawn,
    marked_read,
    hidden_read_state,
    detached,
    want_newer,
    loading_newer,
    reached_end,
    newer_armed,
    forward_count_at_request,
    empty_forward_batches,
    detached_new,
    generation,
});

fields!(VerifyState {
    security,
    flow,
    dismissed,
    newest,
    setting_up,
    last_key,
    deferred,
    unsigned,
    came_at,
    done_at,
    keys_warned,
});

fields!(Threads {
    open,
    drafts,
    list_gen,
});

fields!(ComposerView {
    area,
    width,
    first_row,
    cursor,
});

/// Who logs in after the account of the samples.
const NEXT: &str = "@carol:example.net";
/// How long everything takes that is not a wait of its own: no two steps are at one moment,
/// or what was noted in one would look like what is noted in the next.
const STEP: Duration = Duration::from_secs(5);

/// How a session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    /// The user logs out in the settings.
    Logout,
    /// The server does not know the login any more.
    ByTheServer,
}

const ENDS: [End; 2] = [End::Logout, End::ByTheServer];

/// What the app is filled with.
#[derive(Clone, Copy)]
enum Filling {
    /// A window, by its place in the inventory; `true`: and what the worker answers.
    Window(usize, bool),
    /// An action by its place in the key bindings; the same.
    Action(usize, bool),
    /// An event by its place in the samples.
    Event(usize),
    /// A command written in the composer, by its place among them.
    Command(usize),
    /// Something that was begun, by its place in [`BEGUN`].
    Begun(usize, bool),
    /// A run of `app::random`.
    Random(u64),
}

/// What a user begins that no single action does, by its name.
type Begun = (&'static str, fn(&mut App));

const BEGUN: &[Begun] = &[
    ("what the app keeps of a chat", late_news::keep_of_a_chat),
    ("a chat to open again", |app| {
        app.set_reopen_room("!gone:example.org".to_owned());
    }),
    ("a recording, and to leave", |app| {
        app.perform(Action::RecordVoice);
        app.quit_asked();
    }),
    ("files that wait", |app| app.on_files(picked())),
    ("files that are sent", |app| {
        app.on_files(picked());
        app.perform(Action::Send);
    }),
];

/// Files as a browser hands them over.
fn picked() -> Vec<Picked> {
    ["cat.png", "notes.txt"]
        .into_iter()
        .map(|name| {
            Picked::Read(Source::Bytes {
                name: name.to_owned(),
                mime: String::new(),
                data: vec![1, 2, 3].into(),
                video: None,
                small: None,
            })
        })
        .collect()
}

/// An app with what is around it.
struct Stage {
    app: App,
    worker: UnboundedReceiver<MatrixCmd>,
    /// What the worker was told, oldest first.
    told: Vec<MatrixCmd>,
    storage: MemStorage,
}

impl Stage {
    /// The app as it starts with a worker, at its login screen.
    fn start(platform: Platform) -> Self {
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
        let mut stage = Self {
            app,
            worker,
            told: Vec::new(),
            storage,
        };
        stage.hear(MatrixEvent::NeedLogin { reason: None });
        stage
    }

    /// An app that is under way.
    fn of(app: App, worker: UnboundedReceiver<MatrixCmd>) -> Self {
        Self {
            app,
            worker,
            told: Vec::new(),
            storage: MemStorage::default(),
        }
    }

    fn hear(&mut self, event: MatrixEvent) {
        self.app.on_matrix(event);
        self.turn();
    }

    /// The shell takes what it is asked to do, before it hears of anything else, and the
    /// worker its commands.
    fn turn(&mut self) {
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
        while let Ok(command) = self.worker.try_recv() {
            self.told.push(command);
        }
    }

    fn draw(&mut self) {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| ui::draw(frame, &mut self.app))
            .unwrap();
        self.turn();
    }

    fn samples(&mut self, make: fn(&Asked) -> Vec<MatrixEvent>) {
        let made = make(&Asked {
            app: &self.app,
            commands: &self.told,
        });
        for event in made {
            self.hear(event);
        }
    }

    /// `user` logs in, and the worker tells of one room.
    fn log_in(&mut self, user: &str, room: &str) {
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
    fn answers(&mut self) {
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

    /// The session ends; `false` where the user cannot log out as things are.
    fn end(&mut self, end: End) -> bool {
        // The shell starts another worker for one that crashed.
        if self.app.matrix.is_none() {
            let (handle, worker) = MatrixHandle::for_test();
            self.worker = worker;
            self.app.attach_worker(handle);
        }
        if end == End::Logout {
            self.app.modal = None;
            self.app.perform(Action::OpenSettings);
            self.app.change_setting(Setting::Logout, 0);
            self.app.change_setting(Setting::Logout, 0);
            if !self.app.explicit_logout {
                return false;
            }
            self.turn();
            self.hear(MatrixEvent::LoggedOut);
        }
        self.hear(MatrixEvent::NeedLogin { reason: None });
        self.draw();
        true
    }
}

/// How one run went.
struct Outcome {
    /// What was filled: the fields a leftover of which would be seen.
    filled: Look,
    /// What was left at the login screen, and after somebody else had logged in.
    left: Look,
    left_after_login: Look,
}

/// The windows of the inventory.
fn windows() -> Vec<Fixture> {
    fixtures()
        .into_iter()
        .chain(extra_sweep_fixtures())
        .collect()
}

/// Everything the app is filled with, with its name.
fn fillings() -> Vec<(String, Filling)> {
    let mut all = Vec::new();
    for (at, window) in windows().iter().enumerate() {
        all.push((
            format!("window {}", window.name),
            Filling::Window(at, false),
        ));
        all.push((
            format!("window {}, answers", window.name),
            Filling::Window(at, true),
        ));
    }
    for (at, spec) in ACTIONS.iter().enumerate() {
        if matches!(spec.action, Action::Quit | Action::Suspend) {
            continue;
        }
        all.push((format!("action {}", spec.name), Filling::Action(at, false)));
        all.push((
            format!("action {}, answers", spec.name),
            Filling::Action(at, true),
        ));
    }
    for (at, (name, _)) in samples::EVENTS.iter().enumerate() {
        all.push((format!("event {name}"), Filling::Event(at)));
    }
    for (at, (name, _)) in COMMANDS.iter().enumerate() {
        all.push((format!("command {name}"), Filling::Command(at)));
    }
    for (at, (name, _)) in BEGUN.iter().enumerate() {
        all.push((format!("begun: {name}"), Filling::Begun(at, false)));
        all.push((format!("begun: {name}, answers"), Filling::Begun(at, true)));
    }
    for number in 0..RUNS {
        all.push((format!("run {number}"), Filling::Random(number)));
    }
    all
}

const RUNS: u64 = 200;

/// Fills an app, ends its session and compares it; `None` where the session cannot end so.
fn run(filling: Filling, end: End, platform: Platform) -> Option<Outcome> {
    let (clock, mut old, mut new) = match filling {
        Filling::Random(number) => {
            // The same app, to which nothing happened. Its clock ends before the other's begins.
            let (clock, app, worker) = super::random::played(number, false)?;
            let new = Stage::of(app, worker);
            drop(clock);
            let (clock, app, worker) = super::random::played(number, true)?;
            (clock, Stage::of(app, worker), new)
        }
        _ => {
            let clock = GivenClock::start();
            (clock, Stage::start(platform), Stage::start(platform))
        }
    };
    if !matches!(filling, Filling::Random(_)) {
        clock.pass(STEP);
        old.log_in(samples::ME, samples::ROOM);
        clock.pass(STEP);
    }
    match filling {
        Filling::Window(at, answered) => {
            (windows()[at].setup)(&mut old.app);
            old.draw();
            if answered {
                old.answers();
            }
        }
        Filling::Action(at, answered) => {
            // About every message there is; what it opens for the last one stays open.
            for message in 0..samples::messages().len() {
                old.app.modal = None;
                old.app.timeline.selected = Some(message);
                old.app.perform(ACTIONS[at].action);
                old.draw();
            }
            if answered {
                old.answers();
            }
        }
        Filling::Event(at) => {
            old.samples(samples::EVENTS[at].1);
            old.draw();
        }
        Filling::Command(at) => {
            let command = COMMANDS[at].0;
            old.app
                .composer
                .set_text(&format!("{command} 2026-01-02 cat.png"));
            old.app.perform(Action::Send);
            old.draw();
        }
        Filling::Begun(at, answered) => {
            BEGUN[at].1(&mut old.app);
            old.draw();
            if answered {
                old.answers();
            }
        }
        Filling::Random(_) => {}
    }
    let mut filled = Look::default();
    old.app.look(&new.app, &mut filled);
    clock.pass(STEP);
    if !old.end(end) {
        return None;
    }
    new.hear(MatrixEvent::NeedLogin { reason: None });
    new.draw();
    let mut left = Look::default();
    old.app.look(&new.app, &mut left);
    let kept = new.storage.names();
    for name in old.storage.names() {
        if !kept.contains(&name) {
            left.differ.insert(format!("storage: {name}"), "kept there");
        }
    }
    clock.pass(STEP);
    for stage in [&mut old, &mut new] {
        stage.told.clear();
        stage.log_in(NEXT, "!next:example.net");
    }
    let mut left_after_login = Look::default();
    old.app.look(&new.app, &mut left_after_login);
    Some(Outcome {
        filled,
        left,
        left_after_login,
    })
}

#[test]
fn an_app_whose_session_has_ended_is_as_good_as_new() {
    let fillings = fillings();
    let threads = 4;
    let started = std::time::Instant::now();
    // By field: its type, and which filling left it at which end.
    type Left = BTreeMap<String, (&'static str, BTreeMap<String, Vec<String>>)>;
    let (found, filled, by_debug, all, runs) = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads)
            .map(|thread| {
                let fillings = &fillings;
                scope.spawn(move || {
                    let mut found = Left::new();
                    let mut filled: BTreeMap<String, usize> = BTreeMap::new();
                    let mut by_debug = BTreeMap::new();
                    let mut all = BTreeSet::new();
                    let mut runs = 0;
                    for (name, filling) in fillings.iter().skip(thread).step_by(threads) {
                        let platforms = match filling {
                            Filling::Random(_) => &[Platform::Terminal][..],
                            _ => &[Platform::Terminal, Platform::Browser][..],
                        };
                        for (end, platform) in ENDS
                            .into_iter()
                            .flat_map(|end| platforms.iter().map(move |on| (end, *on)))
                        {
                            let Some(outcome) = run(*filling, end, platform) else {
                                continue;
                            };
                            let name = &format!("{name} ({platform:?})");
                            runs += 1;
                            for path in outcome.filled.differ.into_keys() {
                                *filled.entry(path).or_default() += 1;
                            }
                            for (when, look) in
                                [("", outcome.left), (" + login", outcome.left_after_login)]
                            {
                                for (path, of) in look.differ {
                                    let (_, by) =
                                        found.entry(path).or_insert_with(|| (of, BTreeMap::new()));
                                    by.entry(format!("{end:?}{when}"))
                                        .or_default()
                                        .push(name.clone());
                                }
                                by_debug.extend(look.by_debug);
                                all.extend(look.all);
                            }
                        }
                    }
                    (found, filled, by_debug, all, runs)
                })
            })
            .collect();
        let mut sum = (
            Left::new(),
            BTreeMap::<String, usize>::new(),
            BTreeMap::new(),
            BTreeSet::new(),
            0,
        );
        for thread in threads {
            let (found, filled, by_debug, all, runs) = thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            for (path, (of, by)) in found {
                let entry = sum.0.entry(path).or_insert_with(|| (of, BTreeMap::new()));
                for (end, names) in by {
                    entry.1.entry(end).or_default().extend(names);
                }
            }
            for (path, count) in filled {
                *sum.1.entry(path).or_default() += count;
            }
            sum.2.extend(by_debug);
            sum.3.extend(all);
            sum.4 += runs;
        }
        sum
    });
    println!(
        "{runs} runs in {:?}, {} fields",
        started.elapsed(),
        all.len()
    );
    println!("== differs");
    for (path, (of, by)) in &found {
        println!("{path} | {of}");
        for (end, names) in by {
            let mut shown = names.clone();
            shown.sort();
            shown.truncate(4);
            println!("    {end}: {} | {}", names.len(), shown.join("; "));
        }
    }
    println!("== never filled");
    for path in all.iter().filter(|path| !filled.contains_key(*path)) {
        println!("{path}");
    }
    println!("== by Debug");
    for (path, of) in &by_debug {
        println!("{path} | {of}");
    }
    assert!(found.is_empty(), "{} fields differ", found.len());
}
