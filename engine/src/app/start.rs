//! How an app begins: with a worker for an account, or as the demo. [`App::new_in_scheme`] is what
//! the shells call. It goes by the settings that they have read, loads the theme and looks for the
//! programs that the app can use. Every field has its first value in [`App::with_theme`].
//!
//! What the shell says right after that is in `shell_hooks.rs`, the login screen in `login.rs`.

#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::Rect;

use super::themes::desired_theme_for;
use super::{
    App, ComposeMode, ComposerView, SidebarState, TimelineState, UpdateBanner, WorkerState,
    fs_query, notes, playback, push, question, rows_seen, twice,
};
use crate::action::Pane;
use crate::composer::Composer;
use crate::config::Config;
use crate::keymap::Keymap;
use crate::matrix::{MatrixHandle, SyncStatus};
use crate::model::{Room, demo_rooms};
use crate::probes::Probes;
use crate::scroll::controls::Controls;
use crate::storage::Storage;
use crate::theme::{ColorScheme, DEFAULT_THEME, Theme};
use crate::ui::hit::HitMap;

impl App {
    /// With `matrix` the app shows the account's rooms; without, built-in demo data.
    #[cfg(test)]
    pub(crate) fn new(config: &Config, themes_dir: PathBuf, matrix: Option<MatrixHandle>) -> Self {
        let probes = Box::new(crate::probes::TestProbes::default());
        let storage = Box::new(crate::storage::FsStorage::default().with_themes(themes_dir));
        let mut app = Self::new_in_scheme(config, storage, probes, matrix, ColorScheme::Dark);
        // A click on a notice asks for no window to be raised: the tests that look at
        // the desktop requests see only what they cause.
        app.notification_click_command = None;
        // Nor do they depend on the players and recorders the machine has, or on
        // running over SSH.
        app.audio = playback::AudioState::default();
        app
    }

    pub fn new_in_scheme(
        config: &Config,
        storage: Box<dyn Storage>,
        probes: Box<dyn Probes>,
        matrix: Option<MatrixHandle>,
        color_scheme: ColorScheme,
    ) -> Self {
        let truecolor = probes.truecolor();
        // The theme to start in, read once; the default one only when it cannot be.
        let (dark, light) = config.paired_themes();
        let initial = desired_theme_for(
            color_scheme,
            dark.as_deref(),
            light.as_deref(),
            &config.theme,
        );
        #[expect(
            clippy::expect_used,
            reason = "DEFAULT_THEME names a built-in theme (`theme::tests` load it)"
        )]
        let (theme, failed) = match Theme::load(&initial, storage.as_ref()) {
            Ok(theme) => (theme, None),
            Err(err) => (
                Theme::builtin(DEFAULT_THEME).expect("default theme"),
                Some(err),
            ),
        };
        // The demo's rooms only for the demo: a session's come from the worker.
        let rooms = if matrix.is_some() {
            Vec::new()
        } else {
            demo_rooms()
        };
        let mut app = Self::with_theme(theme, rooms, config, probes, storage);
        app.is_demo = matrix.is_none();
        if matrix.is_some() {
            app.sync = Some(SyncStatus::Connecting);
        }
        app.matrix = matrix;
        app.truecolor = truecolor;
        app.no_color = app.probes.no_color();
        app.theme_names = Theme::available(app.storage.as_ref());
        app.found.image_mode = config.images;
        app.found.secret_store = config.secret_store;
        app.found.ignored_settings = config.ignored.clone();
        app.audio = playback::AudioState::new(
            app.probes.as_ref(),
            &config.audio_player,
            &config.audio_recorder,
            config.audio_speed,
        );
        app.notes = notes::NotesState::new(config, app.probes.as_ref());
        app.collect
            .set_summary_setting(&config.summary_command, app.probes.as_ref());
        app.notification_click_command = Some(config.notification_click_command.clone());
        app.notify_auto = app.probes.notify_auto();
        app.color_scheme = color_scheme;
        app.base_theme = config.theme.clone();
        app.theme_dark = dark.clone();
        app.theme_light = light.clone();
        app.config_theme = config.theme.clone();
        app.config_theme_dark = dark;
        app.config_theme_light = light;
        debug_assert_eq!(initial, app.desired_theme());
        app.wanted_theme.clone_from(&initial);
        match failed {
            None => app.adopt_theme(&initial),
            Some(err) => {
                // The default theme kept is brought down as a loaded one is (see
                // `adopt_theme`).
                if !app.truecolor {
                    app.theme.downgrade_to_256();
                }
                if app.no_color {
                    app.theme.strip_colors();
                }
                app.theme_failed(&initial, &err);
            }
        }
        // Our own setting names, nothing of the user's: fit for the log and the screen.
        let ignored = config.ignored_notice();
        if ignored.is_some() {
            tracing::warn!(settings = ?config.ignored, "values in the config not understood");
        }
        let (keymap, warnings) = Keymap::from_config(config);
        app.keymap = keymap;
        app.found.key_problems = warnings.len();
        for warning in &warnings {
            tracing::warn!(%warning, "invalid key binding in config");
        }
        // One line for both: there is room for one notice only.
        let keys = (!warnings.is_empty())
            .then(|| format!("Key bindings: {} problem(s), see the log", warnings.len()));
        let notices: Vec<String> = ignored.into_iter().chain(keys).collect();
        if !notices.is_empty() {
            app.show_toast(notices.join(" · "));
        }
        app
    }

    /// Demo data with fixed settings; also what the tests render.
    #[cfg(test)]
    pub(crate) fn demo() -> Self {
        let mut app = Self::with_theme(
            Theme::builtin(DEFAULT_THEME).expect("default theme"),
            demo_rooms(),
            &Self::demo_config(),
            Box::new(crate::probes::TestProbes::default()),
            Box::new(crate::storage::FsStorage::default()),
        );
        app.caught_up = true;
        app
    }

    /// The settings of [`Self::demo`]: the defaults, but for what is named here.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(super) fn demo_config() -> Config {
        Config {
            // One line a room: most of the screens the tests look at have the list in them.
            room_previews: false,
            // Not the machine's own folder, so screens look the same everywhere.
            download_dir: "~/Downloads".to_owned(),
            ..Config::default()
        }
    }

    /// The app in `theme` with the plain values of `config`. What of it needs the machine
    /// (programs, themes, keys) is [`Self::new_in_scheme`]'s.
    pub(super) fn with_theme(
        theme: Theme,
        rooms: Vec<Room>,
        config: &Config,
        probes: Box<dyn Probes>,
        storage: Box<dyn Storage>,
    ) -> Self {
        use crate::notify::NotifyMode;
        let mut images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
        images.set_animated_images(config.animated_images);
        // What switching the notifications on brings back.
        let notify_mode_on = match config.notifications {
            NotifyMode::Off | NotifyMode::Auto => NotifyMode::Auto,
            on @ (NotifyMode::Desktop | NotifyMode::Terminal) => on,
        };
        Self {
            platform: crate::platform::Platform::Terminal,
            browser_login: true,
            key_bar: false,
            coarse_pointer: false,
            key_bar_latch: crate::keybar::ModifierLatch::default(),
            preview_commit: None,
            update_banner: UpdateBanner::None,
            page_note: None,
            crash_note: None,
            crash_pill_hidden: false,
            session_unsaved: false,
            earlier_stores: 0,
            crash_note_this_run: false,
            is_demo: true,
            session_restarting: false,
            worker_crashing: false,
            crash_unsure: Vec::new(),
            direct_retries: Default::default(),
            worker_state: WorkerState::Running,
            worker_restarted: false,
            worker_restart_requested: false,
            fs_queries: fs_query::FsQueryState::default(),
            modal_gen: 0,
            enter_moved: None,
            moved_by: None,
            asked: None,
            clicks: twice::Clicks::default(),
            rows_seen: rows_seen::RowsSeen::default(),
            touched: None,
            asking: question::Asking::default(),
            controls: Controls::default(),
            pending_pastes: std::collections::VecDeque::new(),
            next_paste_id: 1,
            rooms,
            active: 0,
            focus: Pane::Composer,
            writing: false,
            sidebar: SidebarState {
                width: config.sidebar_width,
                hidden: config.sidebar_hidden,
                ..SidebarState::default()
            },
            timeline: TimelineState::default(),
            composer: Composer::default(),
            compose_mode: ComposeMode::Normal,
            composer_view: ComposerView {
                width: 80,
                ..ComposerView::default()
            },
            help_open: false,
            help_lines: crate::scroll::Text::default(),
            modal: None,
            matrix: None,
            sync: None,
            sync_trouble: None,
            user_id: None,
            own_profile: None,
            user_info_requests: 0,
            recovery_prompted: false,
            recovery_due: false,
            generation: 0,
            next_gen: 0,
            auto_opened: true,
            first_room: Default::default(),
            reopen_room: None,
            chat_closed: false,
            esc_closes_chat: config.esc_closes_chat,
            rooms_bar: config.rooms_bar,
            active_from: None,
            mention_from: None,
            room_history: Vec::new(),
            window_focused: true,
            focus_lost_at: None,
            clock_seen: None,
            edit_stash: None,
            typing_sent: None,
            typing_from: None,
            keys_went: None,
            field_taken: None,
            field_stale: false,
            field_place: None,
            typing_notices: config.typing_notices,
            read_receipts: config.read_receipts,
            do_not_disturb: config.do_not_disturb,
            window_title: config.window_title,
            title_written: None,
            found: Default::default(),
            read_markers: config.read_markers,
            remove_picture_metadata: config.remove_picture_metadata,
            search_history: config.search_history,
            history_run: crate::matrix::HistoryRun::Off,
            mouse: config.mouse,
            pending_copy: None,
            notify_mode: config.notifications,
            notify_mode_on,
            notify_auto: crate::notify::NotifyMode::Terminal,
            notification_permission: crate::notify::NotificationPermission::Default,
            notification_preview: config.notification_preview,
            count_notices: Vec::new(),
            detailed_notices: Default::default(),
            counted_notices: Default::default(),
            room_previews: config.room_previews,
            link_previews: config.link_previews,
            date_style: config.date_style,
            skin_tone: config.skin_tone,
            big_emoji: config.big_emoji,
            animated_images: config.animated_images,
            quick_reactions_config: config.quick_reactions.clone(),
            today: crate::dates::Clock::System.today(),
            date_clock: crate::dates::Clock::System,
            time_zone: crate::time::Zone::Local.offsets(&crate::time::Zone::Local.now()),
            phone_enter: config.phone_enter,
            text_size: config
                .text_size
                .clamp(crate::config::TEXT_SIZE_MIN, crate::config::TEXT_SIZE_MAX),
            record_voice: config.record_voice,
            push: push::PushState::new(config.push_when_closed),
            doctor_generation: 0,
            previews: crate::previews::PreviewStore::default(),
            spaces: Vec::new(),
            space: None,
            space_at: None,
            space_rooms: Default::default(),
            shown_notices: Vec::new(),
            repaint: false,
            logged_out: false,
            session_started: None,
            pending_notices: Vec::new(),
            download_dir: config.download_dir.clone(),
            notification_click_command: None,
            saving: Default::default(),
            saved: Default::default(),
            confirm_large: None,
            color_scheme: ColorScheme::Dark,
            base_theme: DEFAULT_THEME.to_owned(),
            theme_dark: None,
            theme_light: None,
            wanted_theme: DEFAULT_THEME.to_owned(),
            config_stored: false,
            config_theme: String::new(),
            config_theme_dark: None,
            config_theme_light: None,
            theme_rev: 0,
            timeline_rev: 0,
            ids_of: 0,
            row_cache: None,
            verify: Default::default(),
            theme,
            theme_names: Theme::builtin_names(),
            truecolor: true,
            no_color: false,
            hits: HitMap::default(),
            dragging_splitter: false,
            toast: None,
            toast_truncated: false,
            toast_room: None,
            tell_later: Default::default(),
            screen: Rect::default(),
            should_quit: false,
            suspend_requested: false,
            editor_request: None,
            dirty: true,
            images,
            threads: Default::default(),
            attach: Default::default(),
            big_uploads: Default::default(),
            waited: Default::default(),
            ended: Default::default(),
            quitting: Default::default(),
            queued: Default::default(),
            sends_wait: Default::default(),
            edits: Default::default(),
            drafts: Default::default(),
            offline_drafts: Default::default(),
            explicit_logout: false,
            #[cfg(not(target_family = "wasm"))]
            pending_drafts_load_user: None,
            pending_drafts_remove_requested: false,
            unread: Default::default(),
            complete: Default::default(),
            manage: Default::default(),
            replaced: Default::default(),
            keymap: Keymap::default(),
            search_gen: 0,
            pending_jump: None,
            pending_date_jump: None,
            startup_target: None,
            startup_room: None,
            startup_missing_since: None,
            startup_room_wait: if cfg!(test) {
                Duration::ZERO
            } else {
                Duration::from_secs(4)
            },
            rooms_received: false,
            caught_up: false,
            ignored_users: std::collections::BTreeSet::new(),
            user_search_gen: 0,
            user_search_debounce: None,
            dir_search_gen: 0,
            dir_search_debounce: None,
            devices: Default::default(),
            keywords: Default::default(),
            identities: Default::default(),
            bookmarks: Default::default(),
            recent_emoji: Default::default(),
            emotes: Default::default(),
            audio: Default::default(),
            video: Default::default(),
            video_bottom_rows: 0,
            backdrop_dim: Vec::new(),
            jumbo: Default::default(),
            overlay_cutouts: Vec::new(),
            browser_quick_react: None,
            notes: Default::default(),
            collect: Default::default(),
            gallery_behind: None,
            timeline_viewer: None,
            ringing_call: None,
            probes,
            os_requests: Vec::new(),
            storage,
        }
    }
}
