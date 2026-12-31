//! After a session has ended the app is as good as a new one.
//!
//! An app is filled with what a session can leave: every window (`app::inventory`), every
//! action of the key bindings, every event a worker sends (`app::samples`), what a user can
//! have under way ([`BEGUN`]), and the runs of `app::random`. Then the session ends, by the
//! user's logout or by the server, and the app is compared, field by field, with one that has
//! just been started; and once more after somebody else has logged in to both.
//!
//! What sees the fields is [`fields!`], a pattern without `..`: a new field of `App`, or of a
//! state listed with it, does not compile here until it is named. A field is compared by its
//! own fields where its type has such a line, else by `==`, else by its `Debug` text or the
//! number of what it holds. A difference is told by its path and its type, never by what is
//! in it.
//!
//! What may differ is in [`STAYS`], with the reason. What this cannot see is listed, too: the
//! fields that nothing here fills ([`NEVER_FILLED`]), and those whose text may leave
//! something out ([`BY_DEBUG`]). All three lists are held to what is found.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Debug, Write as _};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::doctor::Found;
use super::inventory::{Fixture, extra_sweep_fixtures, fixtures};
use super::late_news;
use super::question::About;
use super::samples::{self, Asked};
use super::thread::Threads;
use super::{App, ComposerView, Pane, SidebarState, TimelineState};
use crate::action::Action;
use crate::audio::record::{RecordEvent, RecordUpdate, Recording};
use crate::child::Ran;
use crate::clipboard::{self, Done, Tool};
use crate::complete::COMMANDS;
use crate::devices::DevicesState;
use crate::files::{Picked, PickedFile, Source};
use crate::gallery;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::keybar::BarKey;
use crate::keymap::{ACTIONS, Keymap, Preset};
use crate::keywords::KeywordsState;
use crate::matrix::{
    BigUploadState, BigUploadUpdate, Interrupted, KeywordsEvent, MatrixCmd, MatrixEvent,
    MatrixHandle, RecoveryStatus, RoomCategory, SyncStatus,
};
use crate::menu::Run;
use crate::modal::{LoginForm, Modal, Setting, SettingKind};
use crate::model::{ItemRef, Room};
use crate::platform::Platform;
use crate::saved::{LoadProblem, SavedState};
use crate::storage::MemStorage;
use crate::time::given::GivenClock;
use crate::transcode::{self, Converted, TempVideo, Update};
use crate::ui;
use crate::ui::hit::HitId;
use crate::upload::tests::Scratch;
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

/// How many there are, and then each.
impl<T: Fields> Fields for Vec<T> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.len() != new.len());
        for (old, new) in self.iter().zip(new) {
            look.field("each", |look| old.look(new, look));
        }
    }
}

impl<T: Fields> Fields for Option<T> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.is_some() != new.is_some());
        if let (Some(old), Some(new)) = (self, new) {
            old.look(new, look);
        }
    }
}

/// Mostly the number of something that is under way: whether there is one is told apart from
/// which it is.
impl Fields for Option<u64> {
    fn look(&self, new: &Self, look: &mut Look) {
        look.differs::<Self>(self.is_some() != new.is_some());
        if let (Some(old), Some(new)) = (self, new) {
            look.field("number", |look| look.differs::<u64>(old != new));
        }
    }
}

/// The login form is what a session leaves on the screen: its fields one by one.
impl Fields for Modal {
    fn look(&self, new: &Self, look: &mut Look) {
        match (self, new) {
            (Self::Login(old), Self::Login(new)) => {
                look.field("login", |look| old.look(new, look));
            }
            _ => (&&&Pair(self, new)).compare(look),
        }
    }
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
    crash_unsure,
    direct_retries,
    worker_state,
    worker_restarted,
    worker_restart_requested,
    fs_queries,
    modal_gen,
    enter_moved,
    moved_by,
    asked,
    clicks,
    rows_seen,
    touched,
    asking,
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
    waited,
    ended,
    quitting,
    queued,
    sends_wait,
    edits,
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
    at_login,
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

fields!(LoginForm {
    homeserver,
    username,
    password,
    focus,
    busy,
    error,
    error_from_attempt,
    note,
    browser_url,
    code,
    no_code,
    no_browser,
    reauth,
    blocked,
});

fields!(Room {
    id,
    name,
    kind,
    unread,
    bold,
    marked_unread,
    mention,
    mentions,
    online,
    typing,
    messages,
    draft,
    avatar,
    preview,
    server_count,
    alias,
    direct,
    muted,
    encrypted,
    power,
    pinned_ids,
    bridges,
    call_participants,
    lineage,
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

const TERMINAL: &[Platform] = &[Platform::Terminal];
const BROWSER: &[Platform] = &[Platform::Browser];
const BOTH: &[Platform] = &[Platform::Terminal, Platform::Browser];

/// What a user begins that no single action does: its name, where it can be done, and how.
type Begun = (&'static str, &'static [Platform], fn(&mut Stage));

const BEGUN: &[Begun] = &[
    ("every setting changed", BOTH, |stage| {
        for setting in Setting::ALL {
            if let SettingKind::Switch | SettingKind::Choice = setting.kind() {
                stage.app.change_setting(setting, 1);
            }
        }
        stage.app.keymap = Keymap::from_preset(Preset::Vim);
    }),
    ("a day behind other windows", BOTH, |stage| {
        stage.app.on_event(InputEvent::FocusLost);
        stage.clock.pass(Duration::from_secs(86_400));
        stage.app.on_tick();
    }),
    ("a phone, with a window open", BROWSER, |stage| {
        stage.app.set_coarse_pointer(true);
        stage.app.set_key_bar(true);
        stage.app.key_bar_latch.press_bar(BarKey::Ctrl);
        stage.app.request_clipboard_paste();
        stage.app.perform(Action::OpenSettings);
        stage.draw_at(41, 23);
    }),
    ("a click on a message", BOTH, |stage| {
        let kind = MouseEventKind::Down(MouseButton::Left);
        let at = stage.app.hits.entries().iter();
        let message = at.rev().find(|(_, id)| matches!(id, HitId::Message(_)));
        let (rect, _) = message.unwrap();
        let (column, row, modifiers) = (rect.x, rect.y, KeyModifiers::NONE);
        stage.app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }),
    ("a menu that asks before it deletes", BOTH, |stage| {
        let own = samples::messages().iter().rposition(|it| it.own);
        stage.app.set_focus(Pane::Timeline);
        stage.app.timeline.selected = own;
        stage.app.perform(Action::ContextMenu);
        let delete = About::Entry(Run::Do(Action::Delete));
        stage.app.set_window_asks(Some(delete));
    }),
    ("a word that is to notify", BOTH, |stage| {
        stage.app.open_keywords();
        stage.hear(MatrixEvent::Keywords(KeywordsEvent::List {
            watch: stage.app.keywords.next_watch,
            keywords: vec!["lunch".to_owned()],
            total: 1,
        }));
        for letter in "tea".chars() {
            stage.press(KeyCode::Char(letter));
        }
        stage.press(KeyCode::Enter);
    }),
    ("a message that is being written", BOTH, |stage| {
        for letter in "Hello @bo".chars() {
            stage.press(KeyCode::Char(letter));
        }
        // The question for the recovery key waits until it is written.
        stage.hear(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    }),
    (
        "a draft as a session from an earlier run is made anew",
        TERMINAL,
        |stage| {
            // Such a run has no new store, and has not read the account's drafts file yet.
            stage.app.offline_drafts.clear();
            stage.app.offline_drafts.file_due_for(samples::ME);
            stage.press(KeyCode::Char('H'));
            stage.app.flush_draft();
            stage.hear(MatrixEvent::SessionRestarting);
        },
    ),
    ("a notice that is too long for the window", BOTH, |stage| {
        stage
            .app
            .show_toast("It did not go as it should have. ".repeat(9));
        stage.draw_at(41, 8);
    }),
    ("a room that is upgraded", BOTH, |stage| {
        stage.app.note_upgrade(1)
    }),
    ("a room that is looked for", BOTH, |stage| {
        stage.app.perform(Action::FilterUnread);
        stage.app.perform(Action::FilterPeople);
        stage.app.set_focus(Pane::Sidebar);
        stage.press(KeyCode::Char('/'));
        stage.press(KeyCode::Char('l'));
    }),
    ("what the app keeps of a chat", BOTH, |stage| {
        late_news::keep_of_a_chat(&mut stage.app);
    }),
    ("a chat to open again", BOTH, |stage| {
        stage.app.set_reopen_room("!gone:example.org".to_owned());
    }),
    ("a recording, and to leave", BROWSER, |stage| {
        stage.app.perform(Action::RecordVoice);
        stage.app.voice_holds_leaving();
        stage.app.quit_asked();
    }),
    ("a voice message that waits", BROWSER, |stage| {
        stage.app.perform(Action::RecordVoice);
        for event in [
            RecordEvent::Started,
            RecordEvent::Done(Recording::from_bytes(
                b"OggS and so on".to_vec(),
                STEP,
                vec![100, 1024],
                false,
                false,
            )),
        ] {
            let id = stage.app.audio.next_id;
            stage.app.on_recording(RecordUpdate { id, event });
        }
    }),
    ("files that wait", BOTH, |stage| {
        stage
            .app
            .on_files(vec![small("notes.txt"), small("cat.png")]);
    }),
    ("files that wait where nobody sees them", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.draw_at(80, 4);
    }),
    ("files that wait, and to leave", BROWSER, |stage| {
        stage.app.set_reading_files(2);
        stage.app.files_hold_reload();
    }),
    ("files that wait, and to leave anyway", BROWSER, |stage| {
        stage.app.set_reading_files(2);
        stage.app.files_hold_reload();
        stage.app.files_hold_reload();
    }),
    ("files that are sent", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.app.perform(Action::Send);
    }),
    ("files that come back", BOTH, |stage| {
        stage
            .app
            .on_files(vec![small("notes.txt"), small("cat.png")]);
        stage.app.perform(Action::Send);
        let send = stage.app.attach.last_send();
        let refused = Err("The server said no".to_owned());
        let went = Ok(ItemRef::Transaction("notes".to_owned()));
        for (at, result) in [went, refused].into_iter().enumerate() {
            stage.hear(MatrixEvent::FileOfSend { send, at, result });
        }
    }),
    ("a file that is taken back", BOTH, |stage| {
        stage.app.on_files(vec![small("notes.txt")]);
        stage.app.perform(Action::Send);
        stage.app.a_second_passes();
        let mut shown = stage.app.messages().iter();
        stage.app.timeline.selected = shown.rposition(|it| it.local.is_some());
        stage.app.set_focus(Pane::Timeline);
        stage.app.perform(Action::Delete);
    }),
    ("the clipboard is read", TERMINAL, |stage| {
        stage.app.request_paste_with(vec![Tool::WlPaste]);
    }),
    ("a pasted picture", TERMINAL, |stage| {
        let dir = folder();
        stage.app.request_paste_with(vec![Tool::WlPaste]);
        let request = stage.app.take_paste_request().unwrap();
        let result = clipboard::paste_from(&request, &dir.0, |argv, _| {
            Ran::well(match argv.contains(&"--list-types") {
                true => b"image/png\n".to_vec(),
                false => png(),
            })
        });
        let id = request.id;
        stage.app.finish_paste(Done { id, result });
    }),
    ("a video that is looked at", TERMINAL, |stage| {
        stage.a_video();
    }),
    ("a video that was converted", TERMINAL, |stage| {
        let dir = stage.a_video();
        let id = stage.app.attach.conversion_ids;
        let file = TempVideo::create(&dir.0, "film.mp4").unwrap();
        for event in [
            transcode::Event::Found(transcode::Found::NoFfmpeg),
            transcode::Event::Done(Converted { file, size: 3 }),
        ] {
            stage.app.on_transcode(Update { id, event });
        }
    }),
    ("more files than are read at a time", TERMINAL, |stage| {
        let dir = folder();
        let path = dir.file("notes.txt", b"notes");
        stage.app.set_async_fs_queries(false);
        for _ in 0..6 {
            stage
                .app
                .on_files(vec![Picked::Read(Source::Path(path.clone()))]);
            stage.app.perform(Action::Send);
        }
        stage.app.set_async_fs_queries(true);
        stage.turn();
        // The turn of the fifth has come.
        let first = stage.app.attach.last_send() - 5;
        stage.hear(MatrixEvent::FilesSent(first));
    }),
    ("a big file, and one behind it", BROWSER, |stage| {
        stage.a_big_file_and_one_behind_it();
    }),
    ("a file that waited is with the worker", BROWSER, |stage| {
        stage.a_big_file_and_one_behind_it();
        stage.the_big_file_is_sent();
    }),
    (
        "the worker crashes with a file that waited",
        BROWSER,
        |stage| {
            stage.a_big_file_and_one_behind_it();
            stage.the_big_file_is_sent();
            stage.hear(MatrixEvent::WorkerCrashing);
            stage.hear(MatrixEvent::WorkerCrashed);
            stage.next_worker();
        },
    ),
    ("uploads cut off, before there are rooms", BOTH, |stage| {
        stage.hear(MatrixEvent::NeedLogin { reason: None });
        stage.hear(MatrixEvent::LoggedIn {
            user_id: samples::ME.to_owned(),
        });
        stage.hear(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![Interrupted {
                room_id: samples::ROOM.to_owned(),
                name: "cat.mp4".to_owned(),
                size: 3,
                waiting: false,
                maybe_sent: false,
            }],
            more: 2,
        });
    }),
    ("a count of unread messages that rises", BOTH, |stage| {
        for _ in 0..5 {
            stage.clock.pass(STEP);
        }
        let mut room = samples::room(samples::ROOM, "Lunch", RoomCategory::Room);
        room.server_notifications += 1;
        stage.hear(MatrixEvent::Rooms(vec![room]));
    }),
    ("the list of sessions", BOTH, |stage| {
        stage.app.open_sessions()
    }),
    ("the list of keywords", BOTH, |stage| {
        stage.app.open_keywords()
    }),
    ("push that is being switched on", BROWSER, |stage| {
        // An uncompressed point, which is all that is looked at.
        let key = format!("B{}", "A".repeat(86));
        let offer = format!(
            r#"{{"de.tergelius.matrix_rat.push": {{
                "url": "https://example.org/_matrix/push/v1/notify",
                "vapid_public_key": "{key}"
            }}}}"#
        );
        let offer = crate::push::Offer::read(offer.as_bytes());
        stage.app.on_push_offer_for_test(offer);
    }),
    ("a jump to a message that is not there yet", BOTH, |stage| {
        let message = "$earlier:example.org".to_owned();
        stage
            .app
            .jump_to_event(samples::ROOM.to_owned(), message, None);
    }),
    ("a picture of the gallery", BOTH, |stage| {
        stage.app.perform(Action::OpenGallery);
        let Some(Modal::Gallery(list)) = &mut stage.app.modal else {
            panic!("the gallery is open");
        };
        let picture = |item: &gallery::Item| item.kind == gallery::Kind::Picture;
        list.place.selected = list.found.items().iter().position(picture).unwrap();
        stage.press(KeyCode::Enter);
    }),
];

/// A file as a browser hands it over.
fn small(name: &str) -> Picked {
    Picked::Read(Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: vec![1, 2, 3].into(),
        video: None,
        small: None,
    })
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    crate::images::demo_picture(4, 4)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

/// A folder of its own, gone when it is dropped.
fn folder() -> Scratch {
    static MADE: AtomicUsize = AtomicUsize::new(0);
    let number = MADE.fetch_add(1, Ordering::Relaxed);
    Scratch::new(&format!("fresh-{number}"))
}

/// An app with what is around it.
struct Stage {
    app: App,
    worker: UnboundedReceiver<MatrixCmd>,
    /// What the worker was told, oldest first.
    told: Vec<MatrixCmd>,
    storage: MemStorage,
    /// The shell takes nothing: it is still at what it was asked before.
    shell_is_busy: bool,
    clock: Rc<GivenClock>,
}

impl Stage {
    /// The app as it starts with a worker, at its login screen.
    fn start(platform: Platform, clock: &Rc<GivenClock>) -> Self {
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
    fn of(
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

    fn press(&mut self, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.app.on_event(InputEvent::Key(key));
    }

    fn hear(&mut self, event: MatrixEvent) {
        self.app.on_matrix(event);
        self.turn();
    }

    /// The worker takes its commands, and the shell what it is asked to do, before it hears
    /// of anything else.
    fn turn(&mut self) {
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

    fn draw(&mut self) {
        self.draw_at(100, 30);
    }

    fn draw_at(&mut self, width: u16, height: u16) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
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

    /// A video from the disk waits in the composer, and is looked at.
    fn a_video(&mut self) -> Scratch {
        let dir = folder();
        let path = dir.file("film.mov", &[1, 2, 3]);
        self.app
            .on_files(vec![Picked::Read(Source::Path(path.clone()))]);
        let scope = self.app.attach_scope().unwrap();
        self.app.look_at_video(&scope, path, "film.mov".to_owned());
        dir
    }

    /// Sent together: a file that the browser holds, and one that waits until that is sent.
    fn a_big_file_and_one_behind_it(&mut self) {
        let big = PickedFile::from_bytes("film.mp4", "video/mp4", vec![1; 1000]);
        self.app
            .on_files(vec![Picked::Read(Source::Picked(big)), small("notes.txt")]);
        self.app.perform(Action::Send);
        self.turn();
    }

    fn the_big_file_is_sent(&mut self) {
        self.hear(MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 1,
            attempt: 1,
            state: BigUploadState::Sent,
        }));
    }

    /// The shell starts another worker for one that is gone.
    fn next_worker(&mut self) {
        let (handle, worker) = MatrixHandle::for_test();
        self.worker = worker;
        self.app.attach_worker(handle);
    }

    /// Whether the same is kept in the storage as in that of `new`: what is not is told by its
    /// name there.
    fn kept_as_in(&self, new: &Self, look: &mut Look) {
        let (old, new) = (self.storage.contents(), new.storage.contents());
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) {
                look.differ.insert(format!("storage: {name}"), "kept there");
            }
        }
    }

    /// The session ends; `false` where the user cannot log out as things are.
    fn end(&mut self, end: End) -> bool {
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

/// Everything the app is filled with in `part`, with its name.
fn fillings(part: Part) -> Vec<(String, Filling)> {
    let Part::Steps(platform) = part else {
        return (0..RUNS)
            .map(|number| (format!("run {number}"), Filling::Random(number)))
            .collect();
    };
    let mut all = Vec::new();
    let mut both = |name: String, filling: fn(usize, bool) -> Filling, at: usize| {
        all.push((name.clone(), filling(at, false)));
        all.push((format!("{name}, answers"), filling(at, true)));
    };
    for (at, window) in windows().iter().enumerate() {
        both(format!("window {}", window.name), Filling::Window, at);
    }
    for (at, spec) in ACTIONS.iter().enumerate() {
        if !matches!(spec.action, Action::Quit | Action::Suspend) {
            both(format!("action {}", spec.name), Filling::Action, at);
        }
    }
    for (at, (name, on, _)) in BEGUN.iter().enumerate() {
        if on.contains(&platform) {
            both(format!("begun: {name}"), Filling::Begun, at);
        }
    }
    for (at, (name, _)) in samples::EVENTS.iter().enumerate() {
        all.push((format!("event {name}"), Filling::Event(at)));
    }
    for (at, (name, _)) in COMMANDS.iter().enumerate() {
        all.push((format!("command {name}"), Filling::Command(at)));
    }
    all
}

const RUNS: u64 = 200;

/// Fills an app, ends its session and compares it; `None` where the session cannot end so.
fn run(filling: Filling, end: End, platform: Platform) -> Option<Outcome> {
    let (clock, mut old, mut new) = match filling {
        Filling::Random(number) => {
            // The same app, to which nothing happened. Its clock ends before the other's begins.
            let (clock, new, new_worker) = super::random::played(number, false)?;
            drop(clock);
            let (clock, old, old_worker) = super::random::played(number, true)?;
            let clock = Rc::new(clock);
            let of = |app, worker| Stage::of(app, worker, MemStorage::default(), &clock);
            let (old, new) = (of(old, old_worker), of(new, new_worker));
            (clock, old, new)
        }
        _ => {
            let clock = Rc::new(GivenClock::start());
            let (old, new) = (
                Stage::start(platform, &clock),
                Stage::start(platform, &clock),
            );
            (clock, old, new)
        }
    };
    if !matches!(filling, Filling::Random(_)) {
        clock.pass(STEP);
        old.log_in(samples::ME, samples::ROOM);
        clock.pass(STEP);
    }
    // Where no answers come, the shell has not taken either what it is asked last.
    old.shell_is_busy = match filling {
        Filling::Window(_, answered)
        | Filling::Action(_, answered)
        | Filling::Begun(_, answered) => !answered,
        Filling::Event(_) | Filling::Command(_) => true,
        Filling::Random(_) => false,
    };
    match filling {
        Filling::Window(at, answered) => {
            (windows()[at].setup)(&mut old.app);
            old.draw();
            if answered {
                old.answers();
            } else {
                // Into its field, where it has one.
                old.press(KeyCode::Char('a'));
                old.draw();
            }
        }
        Filling::Action(at, answered) => {
            // About every message there is; what it opens for the last one stays open. An odd
            // number of times: a switch does not end as it began.
            for message in (0..samples::messages().len()).chain([0]) {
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
            BEGUN[at].2(&mut old);
            if answered {
                old.draw();
                old.answers();
            }
        }
        Filling::Random(_) => {}
    }
    let mut filled = Look::default();
    old.app.look(&new.app, &mut filled);
    clock.pass(STEP);
    new.shell_is_busy = old.shell_is_busy;
    if !old.end(end) {
        return None;
    }
    new.hear(MatrixEvent::NeedLogin { reason: None });
    let mut left = Look::default();
    old.app.look(&new.app, &mut left);
    // Once more with the login screen drawn.
    old.draw();
    new.draw();
    old.app.look(&new.app, &mut left);
    old.kept_as_in(&new, &mut left);
    clock.pass(STEP);
    for stage in [&mut old, &mut new] {
        stage.shell_is_busy = false;
        stage.turn();
        stage.told.clear();
        stage.log_in(NEXT, "!next:example.net");
    }
    // The list of saved messages that the server's end left in the storage is another
    // account's: whoever logs in is told that, and no more.
    if left.differ.contains_key("storage: saved") {
        let told = LoadProblem::OtherAccount { kept: true }.message();
        let toast = old.app.toast.take();
        assert!(
            toast.is_some_and(|(toast, _)| toast == told),
            "the next account is told nothing, or something else"
        );
    }
    let mut left_after_login = Look::default();
    old.app.look(&new.app, &mut left_after_login);
    old.kept_as_in(&new, &mut left_after_login);
    Some(Outcome {
        filled,
        left,
        left_after_login,
    })
}

/// What one of the tests below looks at: they run beside each other.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// Every filling but the random runs, in an app of this kind.
    Steps(Platform),
    Random,
}

const PARTS: [Part; 3] = [
    Part::Steps(Platform::Terminal),
    Part::Steps(Platform::Browser),
    Part::Random,
];

const TERMINAL_PART: usize = 0;
const BROWSER_PART: usize = 1;
const RANDOM_PART: usize = 2;

/// Where a field differed: at which end, and whether somebody else had logged in since.
type Place = (End, bool);

/// What the runs of a part found.
#[derive(Default)]
struct Report {
    /// By field: its type, and which fillings left it where.
    left: BTreeMap<String, (&'static str, BTreeMap<Place, Vec<String>>)>,
    /// The fields that were filled just before an end.
    filled: BTreeSet<String>,
    /// As in [`Look`].
    by_debug: BTreeSet<String>,
    all: BTreeSet<String>,
    /// How often a session was ended, and after what it could not end so.
    ended: usize,
    not_ended: Vec<String>,
}

impl Report {
    fn add(&mut self, other: Self) {
        for (path, (of, places)) in other.left {
            let (_, by) = self
                .left
                .entry(path)
                .or_insert_with(|| (of, BTreeMap::new()));
            for (place, names) in places {
                by.entry(place).or_default().extend(names);
            }
        }
        self.filled.extend(other.filled);
        self.by_debug.extend(other.by_debug);
        self.all.extend(other.all);
        self.ended += other.ended;
        self.not_ended.extend(other.not_ended);
    }

    fn run(&mut self, name: &str, end: End, outcome: Outcome) {
        self.ended += 1;
        self.filled.extend(outcome.filled.differ.into_keys());
        for (later, look) in [(false, outcome.left), (true, outcome.left_after_login)] {
            for (path, of) in look.differ {
                let (_, by) = self
                    .left
                    .entry(path)
                    .or_insert_with(|| (of, BTreeMap::new()));
                by.entry((end, later)).or_default().push(name.to_owned());
            }
            self.by_debug.extend(look.by_debug.into_keys());
            self.all.extend(look.all);
        }
    }

    /// What `part` finds, looked for once.
    fn of(part: usize) -> &'static Self {
        static FOUND: [OnceLock<Report>; PARTS.len()] = [const { OnceLock::new() }; PARTS.len()];
        FOUND[part].get_or_init(|| {
            const THREADS: usize = 4;
            let part = PARTS[part];
            let platform = match part {
                Part::Steps(platform) => platform,
                Part::Random => Platform::Terminal,
            };
            let fillings = &fillings(part);
            std::thread::scope(|scope| {
                let threads: Vec<_> = (0..THREADS)
                    .map(|thread| {
                        scope.spawn(move || {
                            let mut found = Self::default();
                            for (name, filling) in fillings.iter().skip(thread).step_by(THREADS) {
                                for end in ENDS {
                                    match run(*filling, end, platform) {
                                        Some(outcome) => found.run(name, end, outcome),
                                        None => found.not_ended.push(name.clone()),
                                    }
                                }
                            }
                            found
                        })
                    })
                    .collect();
                let mut found = Self::default();
                for thread in threads {
                    match thread.join() {
                        Ok(more) => found.add(more),
                        Err(panic) => std::panic::resume_unwind(panic),
                    }
                }
                found
            })
        })
    }
}

/// The fields that differ and may not, with where and after what.
fn not_allowed(part: usize) -> String {
    let mut lines = String::new();
    for (path, (of, places)) in &Report::of(part).left {
        for ((end, later), names) in places {
            if STAYS.iter().any(|stays| stays.allows(path, *end, *later)) {
                continue;
            }
            let when = if *later { ", then a login" } else { "" };
            let some = names.iter().take(3).cloned().collect::<Vec<_>>();
            let _ = writeln!(
                lines,
                "{path} ({of}): {end:?}{when}: {} times, after {}",
                names.len(),
                some.join("; ")
            );
        }
    }
    lines
}

/// When a field may differ from that of a new app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    Always,
    /// Until somebody logs in.
    UntilALogin,
    /// Only once somebody has: at the login screen there is none of it.
    SinceALogin,
    /// Where the server ended the session, and the account may come back to it: its own
    /// login finds it again, and no other. A logout takes it.
    ForItsAccount,
}

/// Fields that may differ, and why.
struct Stays {
    when: When,
    why: &'static str,
    fields: &'static [&'static str],
}

impl Stays {
    fn allows(&self, path: &str, end: End, later: bool) -> bool {
        let now = match self.when {
            When::Always => true,
            When::UntilALogin => !later,
            When::SinceALogin => later,
            When::ForItsAccount => end == End::ByTheServer,
        };
        now && self.fields.contains(&path)
    }

    /// Whether `path` still differs as long as it is said to.
    fn is_true_of(&self, path: &str) -> bool {
        let lasts = matches!(self.when, When::Always | When::SinceALogin);
        [TERMINAL_PART, BROWSER_PART].into_iter().any(|part| {
            Report::of(part).left.get(path).is_some_and(|(_, places)| {
                places
                    .keys()
                    .any(|(end, later)| self.allows(path, *end, *later) && (*later || !lasts))
            })
        })
    }
}

const STAYS: &[Stays] = &[
    Stays {
        when: When::Always,
        why: "each app of this test has its own",
        fields: &["matrix", "probes", "storage"],
    },
    Stays {
        when: When::Always,
        why: "they count on, so that nothing late is taken for the next session's",
        fields: &[
            "attach.conversion_ids",
            "attach.readings",
            "attach.sends",
            "attach.session",
            "audio.next_id",
            "big_uploads.next",
            "big_uploads.next_deferred",
            "big_uploads.order",
            "collect.requests",
            "devices.next_request",
            "devices.next_watch",
            "dir_search_gen",
            "doctor_generation",
            "drafts.sends",
            "fs_queries.next_id",
            "generation",
            "identities.last_number",
            "identities.next_watch",
            "images.avatars.rev",
            "images.emotes.rev",
            "images.frame",
            "images.layout_rev",
            "images.next_avatar_id",
            "images.next_bitmap_id",
            "images.next_id",
            "images.playing.next_anim_id",
            "images.spinner",
            "images.viewer_seq",
            "keywords.next_request",
            "keywords.next_watch",
            "manage.requests",
            "modal_gen",
            "next_gen",
            "next_paste_id",
            "notes.notes.rev",
            "previews.rev",
            "push.next_request",
            "search_gen",
            "theme_rev",
            "timeline_rev",
            "user_info_requests",
            "user_search_gen",
            "video.next_id",
        ],
    },
    Stays {
        when: When::Always,
        why: "numbers of the next session's own things, from the counters above",
        fields: &[
            "push.asking.number",
            "push.tidying.number",
            "row_cache.key.emote_pictures",
            "row_cache.key.images",
            "row_cache.key.messages",
            "row_cache.key.notes",
            "row_cache.key.previews",
            "timeline.generation.number",
        ],
    },
    Stays {
        when: When::Always,
        why: "settings: this device's, whoever is logged in",
        fields: &[
            "animated_images",
            "audio.speed",
            "base_theme",
            "big_emoji",
            "config_theme",
            "config_theme_dark",
            "config_theme_light",
            "date_style",
            "do_not_disturb",
            "esc_closes_chat",
            "images.playing.mode",
            "keymap",
            "link_previews",
            "mouse",
            "notes.keep",
            "notify_mode",
            "phone_enter",
            "read_markers",
            "read_receipts",
            "record_voice",
            "remove_picture_metadata",
            "room_previews",
            "rooms_bar",
            "search_history",
            "sidebar.hidden",
            "sidebar.width",
            "skin_tone",
            "text_size",
            "theme",
            "theme_dark",
            "theme_light",
            "typing_notices",
            "wanted_theme",
            "window_title",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the app runs, and what was found out about it",
        fields: &[
            "attach.video_found",
            "clock_seen",
            "coarse_pointer",
            "crash_note",
            "focus_lost_at",
            "found.focus_reports",
            "key_bar",
            "today",
            "window_focused",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the user's hands are: the login form, too, must know that somebody was \
              just typing or clicking",
        fields: &[
            "clicks.last",
            "enter_moved",
            "focus",
            "help_lines",
            "identities.changed_at",
            "key_bar_latch",
            "moved_by",
            "verify.last_key",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the user's hands are, too, but these two hold the ids of the room, and of \
              its open thread, that the ended session was at: until the next input, and \
              nothing shows them",
        fields: &["field_place", "keys_went"],
    },
    Stays {
        when: When::Always,
        why: "they hold no id and last 0.7 s: a press within that time is still the one \
              before, and answers nothing",
        fields: &["asked", "clicks.once_more"],
    },
    Stays {
        when: When::Always,
        why: "of the last frame, by the settings and the size above: made anew with the next",
        fields: &[
            "composer_view.area",
            "composer_view.cursor",
            "composer_view.width",
            "hits",
            "row_cache.key.big",
            "row_cache.key.dates",
            "row_cache.key.theme",
            "row_cache.key.width",
            "row_cache.rows",
            "rows_seen.rows",
            "timeline.page",
            "title_written",
            "video_bottom_rows",
        ],
    },
    Stays {
        when: When::SinceALogin,
        why: "the pictures of the room list, which a user can hide: then there are none",
        fields: &["images.avatars.items"],
    },
    Stays {
        when: When::UntilALogin,
        why: "of the last frame, or of the login screen itself",
        fields: &[
            "auto_opened",
            "backdrop_dim",
            "browser_quick_react",
            "composer_view.first_row",
            "explicit_logout",
            "field_taken",
            "images.animating",
            "images.encoded_this_frame",
            "overlay_cutouts",
            "screen",
            "sidebar.reveal_cursor",
        ],
    },
    Stays {
        when: When::UntilALogin,
        why: "for the shell, which takes them at its next turn, before it hears of any event",
        fields: &[
            "audio.browser_record_control",
            "field_stale",
            "images.redraw",
            "images.released_bitmaps",
            "pending_drafts_remove_requested",
            "repaint",
        ],
    },
    Stays {
        when: When::UntilALogin,
        why: "for the shell, too: what takes something down, and what the user has just asked \
              to have (`OsRequest::outlives_the_session` says it of each kind)",
        fields: &["os_requests"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the account wrote and has not sent, and the messages it saved",
        fields: &[
            "offline_drafts.active_owner",
            "offline_drafts.by_owner",
            "offline_drafts.file_due",
            "offline_drafts.kept_chats",
            "storage: saved",
            "storage: saved.other-account",
        ],
    },
    Stays {
        when: When::ForItsAccount,
        why: "how many files, voice messages and changes went with its session, until it is told",
        fields: &["ended.by_account"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the store that this run began with held, as long as the account's drafts \
              file may still be read: a text that is in both was stored before",
        fields: &["offline_drafts.first_told"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the account's new stores held of their own: no text of its drafts file, \
              which is older, may take the place of what came back there",
        fields: &["offline_drafts.new_stores"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the store of the session that has just ended was given last: what of it that \
              has kept is said after this",
        fields: &["offline_drafts.given"],
    },
];

/// Fields that nothing here fills: whether they stay is not seen.
const NEVER_FILLED: &[(&str, &[&str])] = &[
    (
        "settings, and what this machine or browser is: a session's end leaves them alone",
        &[
            "audio.browser",
            "audio.browser_record_supported",
            "audio.dir",
            "audio.player",
            "audio.recorder",
            "audio.recorder_setting",
            "audio.setting",
            "audio.ssh",
            "bookmarks.clock",
            "bookmarks.stored",
            "browser_login",
            "collect.command",
            "collect.summary_setting",
            "color_scheme",
            "config_stored",
            "crash_note_this_run",
            "crash_pill_hidden",
            "date_clock",
            "download_dir",
            "found.config_broken",
            "found.ignored_settings",
            "found.image_mode",
            "found.key_problems",
            "found.keyboard_enhanced",
            "found.placeholders_broken",
            "found.secret_store",
            "found.text_sizing",
            "fs_queries.async_mode",
            "images.browser_avatars_enabled",
            "images.browser_metrics",
            "images.browser_pictures_enabled",
            "images.encode_budget",
            "images.encoder",
            "images.graphics",
            "images.platform",
            "images.playing.browser",
            "images.playing.browser_max_bytes",
            "images.playing.most_bytes",
            "images.playing.reduced_motion",
            "images.playing.rest",
            "is_demo",
            "keywords.demo",
            "modal.login.no_browser",
            "no_color",
            "notes.dir",
            "notes.stored",
            "notes.transcribe_command",
            "notes.transcribe_model",
            "notes.transcriber",
            "notes.translate_command",
            "notes.translate_language",
            "notes.translator",
            "notification_click_command",
            "notification_permission",
            "notification_preview",
            "notify_auto",
            "notify_mode_on",
            "page_note",
            "platform",
            "preview_commit",
            "push.lang",
            "push.support",
            "push.wanted",
            "quick_reactions_config",
            "theme_names",
            "truecolor",
            "update_banner",
            "video.browser",
        ],
    ),
    (
        "what is written in the program, the same in every app",
        &["images.avatars.rules", "images.emotes.rules"],
    ),
    (
        "what the user named at the start of the program, for the login to come",
        &[
            "startup_missing_since",
            "startup_room",
            "startup_room_wait",
            "startup_target",
        ],
    ),
    (
        "what the entries of lists are made into numbers with: it tells nothing of them",
        &["rows_seen.hashes"],
    ),
    (
        "counters: they count on, and nothing here counts them",
        &[
            "bookmarks.next_request",
            "notes.next_id",
            "notes.notes.next_seq",
        ],
    ),
    (
        "the account's, where the server ended the session: what is known of its file of \
         drafts, which its own login finds again. A logout takes it, and each login reads the \
         file anew",
        &[
            "offline_drafts.applied_file_owner",
            "offline_drafts.file_changed",
            "offline_drafts.file_is_last",
            "offline_drafts.file_is_written",
            "offline_drafts.file_locked",
            "offline_drafts.file_waits",
            "offline_drafts.unmerged_file",
        ],
    ),
    (
        "for the shell, as its fellow of the recorder is in `STAYS`: the word to stop is in it",
        &["audio.browser_control"],
    ),
    (
        "while an input is handled or a frame drawn, or for the shell to take",
        &[
            "asking.by_held_key",
            "asking.in_frame",
            "asking.stays",
            "clicks.is_a_key",
            "dragging_splitter",
            "editor_request",
            "images.garbage",
            "jumbo.pending",
            "jumbo.placements",
            "jumbo.standing",
            "rows_seen.by_others",
            "rows_seen.refused",
            "should_quit",
            "suspend_requested",
            "touched",
            "typing_from",
            "worker_restart_requested",
        ],
    ),
    (
        "of the rows as they are drawn, laid out anew for the next session's room",
        &[
            "row_cache.anchor",
            "row_cache.colour_tries",
            "row_cache.emote_wants",
            "row_cache.just_drawn",
            "row_cache.key.direct",
            "row_cache.key.emotes",
            "row_cache.key.revealed",
            "row_cache.key.room",
            "row_cache.key.way_back",
            "row_cache.memo",
            "row_cache.wants",
        ],
    ),
    (
        "of the session: only the random runs fill them, now and then",
        &[
            "attach.stash",
            "devices.catch_request",
            "devices.key_at_work",
            "devices.recovery_request",
            "drafts.edited",
            "sidebar.scroll",
            "timeline.scroll",
            "verify.dismissed",
            "verify.done_at",
        ],
    ),
    (
        "of the session: a logout empties each of them, but one that stayed would not be seen \
         here",
        &[
            "audio.current",
            "audio.leaving_anyway",
            "audio.record_start",
            "audio.shown",
            "audio.start",
            "bookmarks.at_login",
            "bookmarks.confirm",
            "bookmarks.notices",
            "bookmarks.store.announced",
            "bookmarks.store.copy_first",
            "bookmarks.store.locked",
            "bookmarks.store.next_due",
            "bookmarks.waiting",
            "collect.archive",
            "collect.running",
            "collect.start",
            "complete.active",
            "complete.dismissed_start",
            "complete.draft_marks",
            "complete.edit_had_mentions",
            "complete.marks",
            "complete.thread_marks",
            "composer.selection",
            "crash_unsure",
            "devices.catch_again",
            "devices.grant",
            "devices.leave_asked",
            "devices.leaving_anyway",
            "devices.pending_dismiss_hint",
            "devices.pending_key",
            "devices.recovery_reset",
            "devices.retried",
            "drafts.late",
            "drafts.unseen_elsewhere",
            "ended.cut",
            "fs_queries.avatar_prepare",
            "fs_queries.default_export",
            "fs_queries.drop_single_file",
            "fs_queries.export_stat",
            "fs_queries.import_stat",
            "fs_queries.paste_paths",
            "fs_queries.path_complete",
            "fs_queries.pending_send",
            "fs_queries.saved_file",
            "fs_queries.upload_complete",
            "identities.pending",
            "images.avatar_retries",
            "images.avatars.requests",
            "images.avatars.scaling",
            "images.busy_picture_retries",
            "images.emotes.file_bytes",
            "images.emotes.files",
            "images.emotes.items",
            "images.emotes.requests",
            "images.emotes.scaling",
            "images.emotes_painted_over",
            "images.kitty_cells",
            "images.picture_guards",
            "images.picture_placements",
            "images.picture_retries",
            "images.playing.browser_anim_in_decode",
            "images.playing.browser_anim_no_room",
            "images.playing.browser_anim_ready",
            "images.playing.browser_anim_retry",
            "images.playing.browser_anim_unplayable",
            "images.playing.browser_requests",
            "images.playing.full_anim_requested",
            "images.playing.known",
            "images.playing.motions",
            "images.playing.requests",
            "images.playing.started",
            "images.playing.too_large",
            "images.previews",
            "images.unverified",
            "manage.demo_suggested",
            "manage.leaving",
            "modal.login.error_from_attempt",
            "notes.notes.locked",
            "notes.notes.map",
            "notes.runs",
            "notes.starts",
            "notes.wavs",
            "push.active",
            "push.trouble",
            "replaced.drafts",
            "replaced.following",
            "replaced.hidden",
            "replaced.kept",
            "replaced.last",
            "replaced.shown",
            "timeline.auto_fill_failed",
            "timeline.count_at_request",
            "timeline.detached",
            "timeline.detached_new",
            "timeline.forward_count_at_request",
            "timeline.hidden_read_state",
            "timeline.loading_newer",
            "timeline.loading_older",
            "timeline.marked_read",
            "timeline.older_failed",
            "timeline.older_failures",
            "timeline.want_newer",
            "unread.read",
            "verify.keys_warned",
            "verify.unsigned",
        ],
    ),
];

/// Fields compared by a text that leaves something out ([`Look::by_debug`]), and why that
/// hides nothing of a session.
const BY_DEBUG: &[(&str, &[&str])] = &[
    (
        "no session's: the worker's channel, the settings and the clock",
        &["bookmarks.clock", "keymap", "matrix", "theme"],
    ),
    (
        "a new app has none at its login screen, where one that was left is seen: only after \
         the login there are some in both",
        &[
            "images.avatars.items",
            "images.entries",
            "images.requests",
            "rooms.each.messages",
            "row_cache.memo",
        ],
    ),
    ("their text leaves nothing out", &["hits", "manage.leaving"]),
    (
        "numbers, which each app makes in a way of its own: the rows they are of are in `hits`",
        &["rows_seen.hashes", "rows_seen.rows"],
    ),
];

/// That what `part` left is allowed: its fields and fillings are told, nothing in them.
fn assert_as_good_as_new(part: usize) {
    let Report {
        ended, not_ended, ..
    } = Report::of(part);
    // At most one in twenty.
    assert!(
        *ended > 0 && not_ended.len() * 20 <= *ended + not_ended.len(),
        "{ended} sessions could be ended, {} not: after {}",
        not_ended.len(),
        not_ended.join("; ")
    );
    let not_allowed = not_allowed(part);
    assert!(
        not_allowed.is_empty(),
        "left of the session; each goes in `App::reset_session`, or stays for a reason that \
         `STAYS` gives:\n{not_allowed}"
    );
}

#[test]
fn a_terminal_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(TERMINAL_PART);
}

#[test]
fn a_browser_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(BROWSER_PART);
}

#[test]
fn whatever_was_done_an_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(RANDOM_PART);
}

#[test]
fn the_pictures_of_the_samples_are_whole() {
    for (picture, format) in [
        (samples::PNG, image::ImageFormat::Png),
        (samples::GIF, image::ImageFormat::Gif),
    ] {
        let picture = image::load_from_memory_with_format(picture, format).unwrap();
        assert_eq!((picture.width(), picture.height()), (1, 1));
    }
}

/// Red for a field that is new in one of the lists of what is not seen, and for one that is
/// in a list and need not be. The random runs do not count here: what they reach changes with
/// every new key and window.
#[test]
fn the_lists_of_what_stays_and_of_what_is_not_seen_are_true() {
    let mut wrong = String::new();
    for stays in STAYS {
        for path in stays.fields {
            if !stays.is_true_of(path) {
                let _ = writeln!(
                    wrong,
                    "{path} does not differ as `STAYS` says ({:?}: {})",
                    stays.when, stays.why
                );
            }
        }
    }
    let (mut filled, mut by_debug, mut all) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for part in [TERMINAL_PART, BROWSER_PART] {
        let report = Report::of(part);
        filled.extend(report.filled.iter().chain(report.left.keys()));
        by_debug.extend(&report.by_debug);
        all.extend(&report.all);
    }
    let never: BTreeSet<_> = all
        .into_iter()
        .filter(|path| {
            // The rooms of an app are looked at one by one only where the new one has some.
            let whole = path.split_once(".each.").map(|(whole, _)| whole.to_owned());
            !filled.contains(*path) && whole.is_none_or(|whole| !filled.contains(&whole))
        })
        .collect();
    for (list, found, listed) in [
        ("NEVER_FILLED", never, NEVER_FILLED),
        ("BY_DEBUG", by_debug, BY_DEBUG),
    ] {
        let listed: BTreeSet<_> = listed.iter().flat_map(|(_, fields)| *fields).collect();
        for path in &found {
            if !listed.contains(&path.as_str()) {
                let _ = writeln!(wrong, "{path} is not in `{list}`");
            }
        }
        for path in listed {
            if !found.iter().any(|found| found == path) {
                let _ = writeln!(wrong, "{path} need not be in `{list}` any more");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
