//! What the browser leaves out: the actions of [`BROWSER_HIDDEN_ACTIONS`], from the palette to the
//! menus and the list of keys, and the hints that would name them. Saving the encryption keys to a
//! file and reading them from one is not hidden but grey, with the reason.

use matrix_sdk::ruma::events::room::MediaSource;

use super::{click, key, picture_message, render, rich_app, voice_message};
use crate::action::{Action, Dir, Pane};
use crate::app::App;
use crate::devices::{Click, KeysStage};
use crate::input::{KeyCode, KeyModifiers};
use crate::keymap::{ACTIONS, Context, Keymap};
use crate::menu::{self, Run};
use crate::modal::{LoginForm, Modal, Setting};
use crate::model::{Attachment, MediaKind, Message, Room, RoomKind};
use crate::palette::{Palette, Target};
use crate::platform::{BROWSER_HIDDEN_ACTIONS, BROWSER_KEYS_UNAVAILABLE, Platform};
use crate::theme::{Role, Theme};
use crate::ui;
use crate::ui::hit::HitId;

#[test]
fn hidden_actions_absent_from_palette_help_menus_and_key_list_in_browser() {
    // --- 1. Command palette ---
    // All of them have an entry there, with a key or without one.
    let term_app = rich_app(Platform::Terminal);
    let web_app = rich_app(Platform::Browser);

    let term_palette = Palette::open(term_app.palette_context());
    let web_palette = Palette::open(web_app.palette_context());

    let palette_actions = |palette: &Palette| -> Vec<Action> {
        palette
            .entries
            .iter()
            .filter_map(|e| match e.target {
                Target::Action(action) => Some(action),
                Target::Room(_) | Target::Space(_) | Target::Theme(_) => None,
            })
            .collect()
    };
    let term_pal_actions = palette_actions(&term_palette);
    let web_pal_actions = palette_actions(&web_palette);

    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            !web_pal_actions.contains(&action),
            "hidden action {action:?} leaked into Browser palette"
        );
        // `SeekAudio` is skipped from the palette on both platforms (cursor/seek stepping).
        if !matches!(action, Action::SeekAudio(_)) {
            assert!(
                term_pal_actions.contains(&action),
                "expected {action:?} in Terminal palette"
            );
        }
    }

    // --- 2. Help overlay ---
    // Bind any hidden action that has no default binding (e.g. TranscribeAgain,
    // TranslateAgain, CatchUp) so the test proves all 17 are present on Terminal
    // and absent on Browser, derived directly from what `ui::help::sections()` draws.
    let mut all_bound = Keymap::default();
    let extra_keys = [
        (Context::Timeline, Action::TranscribeAgain, KeyCode::F(9)),
        (Context::Timeline, Action::TranslateAgain, KeyCode::F(10)),
        (Context::Global, Action::CatchUp, KeyCode::F(11)),
    ];
    for (ctx, action, code) in extra_keys {
        all_bound.apply_rebind(ctx, action, code, KeyModifiers::NONE);
    }

    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let help_descriptions = |platform: Platform| -> Vec<String> {
        ui::help::sections(&theme, &all_bound, platform)
            .into_iter()
            .flat_map(|(_, lines)| lines.into_iter().skip(1))
            .map(|line| line.spans[1].content.to_string())
            .collect()
    };
    let term_help_descs = help_descriptions(Platform::Terminal);
    let web_help_descs = help_descriptions(Platform::Browser);
    for &action in &BROWSER_HIDDEN_ACTIONS {
        let desc = all_bound
            .bindings()
            .iter()
            .find(|b| b.action == action)
            .unwrap_or_else(|| panic!("expected binding for {action:?}"))
            .description;
        assert!(
            term_help_descs.iter().any(|d| d == desc),
            "expected {action:?} ({desc:?}) in Terminal help"
        );
        assert!(
            !web_help_descs.iter().any(|d| d == desc),
            "hidden action {action:?} ({desc:?}) leaked into Browser help"
        );
    }

    // L1: empty contexts keep their heading on Terminal (unchanged terminal behaviour).
    let mut empty_sidebar = Keymap::default();
    let sidebar_actions: Vec<Action> = empty_sidebar
        .bindings()
        .iter()
        .filter(|b| b.context == Context::Sidebar)
        .map(|b| b.action)
        .collect();
    for action in sidebar_actions {
        empty_sidebar
            .unbind_action(Context::Sidebar, action)
            .unwrap();
    }
    let empty_sections = ui::help::sections(&theme, &empty_sidebar, Platform::Terminal);
    assert!(
        empty_sections
            .iter()
            .any(|(ctx, lines)| *ctx == Context::Sidebar && lines.len() == 1),
        "empty context heading should stay on Terminal"
    );

    // Also render the actual help overlay and check that Quit ("Ctrl-Q") and
    // SearchEverywhere ("Search all rooms") show on Terminal and vanish on Browser.
    let mut term_help = rich_app(Platform::Terminal);
    term_help.help_open = true;
    let (_, term_screen) = render(&mut term_help, 120, 60);
    assert!(term_screen.contains("Search all rooms"), "{term_screen}");
    assert!(
        term_screen.contains("Suspend to the shell"),
        "{term_screen}"
    );

    let mut web_help = rich_app(Platform::Browser);
    web_help.help_open = true;
    let (_, web_screen) = render(&mut web_help, 120, 60);
    assert!(!web_screen.contains("Search all rooms"), "{web_screen}");
    assert!(!web_screen.contains("Suspend to the shell"), "{web_screen}");

    // --- 3. Context menus ---
    let menu_actions_for = |platform: Platform| -> Vec<Action> {
        let mut actions = Vec::new();
        // Voice message (PlayAudio, Transcribe, TranscribeAgain)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Picture message (OpenExternal)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Text message (Translate, TranslateAgain)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(2);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Room menu (CatchUp)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Sidebar);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Composer menu (RecordVoice)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Composer);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        actions
    };

    let term_menu_actions = menu_actions_for(Platform::Terminal);
    let web_menu_actions = menu_actions_for(Platform::Browser);
    for expected in [
        Action::PlayAudio,
        Action::Transcribe,
        Action::TranscribeAgain,
        Action::Translate,
        Action::TranslateAgain,
        Action::OpenExternal,
        Action::CatchUp,
        Action::RecordVoice,
    ] {
        assert!(
            term_menu_actions.contains(&expected),
            "expected {expected:?} in Terminal menus"
        );
    }
    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            !web_menu_actions.contains(&action),
            "hidden action {action:?} leaked into Browser menus"
        );
    }
    // Directly verify `menu::filter_for_platform` filters every one of the 17 actions.
    let mut synthetic: Vec<menu::Item> = BROWSER_HIDDEN_ACTIONS
        .iter()
        .map(|&action| menu::Item {
            label: "x".into(),
            hint: String::new(),
            run: Some(Run::Do(action)),
            confirm: None,
        })
        .collect();
    let mut term_synth = synthetic.clone();
    menu::filter_for_platform(&mut term_synth, Platform::Terminal);
    assert_eq!(term_synth.len(), BROWSER_HIDDEN_ACTIONS.len());
    menu::filter_for_platform(&mut synthetic, Platform::Browser);
    assert!(synthetic.is_empty());

    // --- 4. Key-bindings editor (key list) ---
    let mut term_keys = rich_app(Platform::Terminal);
    term_keys.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(term_editor)) = &term_keys.modal else {
        panic!("Terminal keybinds editor did not open");
    };
    let mut web_keys = rich_app(Platform::Browser);
    web_keys.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(web_editor)) = &web_keys.modal else {
        panic!("Browser keybinds editor did not open");
    };

    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            term_editor.rows().iter().any(|r| r.action == action),
            "expected {action:?} in Terminal key list"
        );
        assert!(
            !web_editor.rows().iter().any(|r| r.action == action),
            "hidden action {action:?} leaked into Browser key list"
        );
    }

    // --- 5. Pressing a bound key for every hidden action on Browser is a no-op ---
    for &action in &BROWSER_HIDDEN_ACTIONS {
        let spec = ACTIONS
            .iter()
            .find(|s| s.action == action)
            .unwrap_or_else(|| panic!("missing ACTIONS spec for {action:?}"));
        let mut app = rich_app(Platform::Browser);
        match spec.default_context {
            Context::Global | Context::Composer => app.set_focus(Pane::Composer),
            Context::Sidebar => app.set_focus(Pane::Sidebar),
            Context::Timeline => {
                app.set_focus(Pane::Timeline);
                app.timeline.selected = Some(match action {
                    Action::OpenExternal => 1,
                    Action::Translate | Action::TranslateAgain => 2,
                    _ => 0,
                });
            }
        }
        app.keymap.apply_rebind(
            spec.default_context,
            action,
            KeyCode::F(12),
            KeyModifiers::NONE,
        );
        let _ = app.take_os_requests();
        app.toast = None;

        key(&mut app, KeyCode::F(12));

        assert!(!app.should_quit(), "{action:?} should not quit");
        assert!(!app.suspend_requested, "{action:?} should not suspend");
        assert!(app.modal.is_none(), "{action:?} opened a modal");
        assert!(
            app.take_os_requests().is_empty(),
            "{action:?} emitted an OS request"
        );
        assert!(
            app.toast.is_none(),
            "{action:?} showed a toast: {:?}",
            app.toast
        );
        assert!(
            app.take_audio_start().is_none(),
            "{action:?} started audio playback"
        );
        assert!(
            app.take_record_start().is_none(),
            "{action:?} started recording"
        );
        assert!(
            app.take_editor_request().is_none(),
            "{action:?} requested external editor"
        );
        assert!(
            app.take_paste_request().is_none(),
            "{action:?} requested paste picture"
        );
        assert!(
            app.take_note_starts().is_empty(),
            "{action:?} started a note command"
        );
        assert!(
            app.take_summary_start().is_none(),
            "{action:?} started a summary command"
        );

        // Direct `perform` returns before setting `dirty` (also catches actions
        // like PauseAudio/SeekAudio that have no visible effect when idle).
        app.dirty = false;
        app.perform(action);
        assert!(!app.dirty, "{action:?} dirtied app on Browser");
    }

    // Direct `perform` for `SeekAudio` also stays a no-op with no side effects.
    let mut app = rich_app(Platform::Browser);
    app.toast = None;
    for dir in [Dir::Left, Dir::Right] {
        app.perform(Action::SeekAudio(dir));
        assert!(app.modal.is_none());
        assert!(app.toast.is_none());
        assert!(app.take_os_requests().is_empty());
        assert!(app.take_audio_start().is_none());
    }
}

#[test]
fn browser_hides_login_quit_catchup_completion_viewer_external_and_status_play() {
    // --- M1: Login footer omits Quit on Browser (idle and busy) ---
    for busy in [None, Some("Logging in…")] {
        let make_login = |platform: Platform| {
            let mut app = App::demo();
            app.set_platform(platform);
            let mut form = LoginForm::new(None);
            form.busy = busy.map(str::to_owned);
            app.modal = Some(Modal::Login(form));
            let (_, screen) = render(&mut app, 90, 25);
            screen
        };
        let term = make_login(Platform::Terminal);
        let web = make_login(Platform::Browser);
        assert!(term.contains("quit"), "expected quit on Terminal:\n{term}");
        assert!(
            !web.contains("quit"),
            "Quit should not appear in Browser login footer:\n{web}"
        );
        if busy.is_some() {
            assert!(web.contains("Esc cancel"), "{web}");
        } else {
            assert!(web.contains("Tab next · Enter continue"), "{web}");
        }
    }

    // --- M2: `/catchup` absent from slash-command completion on Browser ---
    let has_catchup = |platform: Platform, input: &str| -> bool {
        let mut app = rich_app(platform);
        app.set_focus(Pane::Composer);
        app.composer.set_text(input);
        app.sync_completion();
        app.complete
            .active
            .as_ref()
            .is_some_and(|c| c.items.iter().any(|i| i.primary == "/catchup"))
    };
    assert!(has_catchup(Platform::Terminal, "/"));
    assert!(has_catchup(Platform::Terminal, "/catch"));
    assert!(!has_catchup(Platform::Browser, "/"));
    assert!(!has_catchup(Platform::Browser, "/catch"));
    // Backstop refusal still triggers if typed manually in Browser.
    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Composer);
    web.composer.set_text("/catchup");
    web.perform(Action::Send);
    assert_eq!(
        web.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Catching up is not available in the browser")
    );

    // --- L2: Image viewer footer omits "system viewer" on Browser ---
    let img = picture_message("p2").image.unwrap();
    let mut term_viewer = rich_app(Platform::Terminal);
    term_viewer.images.open_viewer(&img);
    let (_, term_img) = render(&mut term_viewer, 80, 25);
    assert!(term_img.contains("system viewer"), "{term_img}");

    let mut web_viewer = rich_app(Platform::Browser);
    web_viewer.images.open_viewer(&img);
    let (_, web_img) = render(&mut web_viewer, 80, 25);
    assert!(!web_img.contains("system viewer"), "{web_img}");
    assert!(web_img.contains("Esc close"), "{web_img}");

    // --- L5 & N1: Status bar omits "play" (and does not fall through to "view" on
    // videos with a thumbnail) on Browser ---
    let video_with_thumbnail = |id: &str| {
        let mut msg = picture_message(id);
        let key = format!("mxc://example.org/{id}-vid");
        let source = MediaSource::Plain(key.clone().into());
        msg.body = "▶ clip.mp4".into();
        msg.file = Some(Attachment {
            key,
            name: "clip.mp4".into(),
            kind: MediaKind::Video,
            size: Some(1024 * 1024),
            source: Box::new(source),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        msg
    };
    let status_bar_for_msg = |platform: Platform, msg: Message| {
        let mut app = App::demo();
        let mut room = Room::new("!room:example.org", "general", RoomKind::Room);
        room.messages = vec![msg];
        app.rooms = vec![room];
        app.active = 0;
        app.set_platform(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        let (_, screen) = render(&mut app, 120, 30);
        screen.lines().last().unwrap_or("").to_owned()
    };
    // Voice message (no in-app player): "play" on Terminal, absent on Browser.
    let term_last = status_bar_for_msg(Platform::Terminal, voice_message("v2"));
    assert!(term_last.contains("play"), "{term_last}");
    let web_last = status_bar_for_msg(Platform::Browser, voice_message("v2"));
    assert!(!web_last.contains("play"), "{web_last}");
    // Video with a thumbnail: "play" (never "view") on Terminal and from
    // `timeline_open_hint` on Browser once the page registers its `<video>` element
    // (the browser's status line itself has no hints).
    let vid_msg = video_with_thumbnail("vid1");
    let term_vid = status_bar_for_msg(Platform::Terminal, vid_msg.clone());
    assert!(term_vid.contains("play"), "{term_vid}");
    let web_no_vid = status_bar_for_msg(Platform::Browser, vid_msg);
    assert!(
        !web_no_vid.contains("play") && !web_no_vid.contains("view"),
        "browser bottom bar omits per-message hints:\n{web_no_vid}"
    );
    let mut web_vid_app = App::demo();
    let mut vid_room = Room::new("!room:example.org", "general", RoomKind::Room);
    vid_room.messages = vec![video_with_thumbnail("vid2")];
    web_vid_app.rooms = vec![vid_room];
    web_vid_app.active = 0;
    web_vid_app.set_platform(Platform::Browser);
    web_vid_app.set_focus(Pane::Timeline);
    web_vid_app.timeline.selected = Some(0);
    assert_eq!(
        crate::ui::timeline_open_hint(&web_vid_app, &web_vid_app.rooms[0].messages[0], false),
        None
    );
    web_vid_app.set_video_formats(crate::video::Formats::ALL);
    assert_eq!(
        crate::ui::timeline_open_hint(&web_vid_app, &web_vid_app.rooms[0].messages[0], false),
        Some("play")
    );
    let (_, web_vid_screen) = render(&mut web_vid_app, 120, 30);
    let web_vid = web_vid_screen.lines().last().unwrap_or("");
    assert!(
        !web_vid.contains("view"),
        "video with thumbnail must never show view in Browser:\n{web_vid}"
    );
}

#[test]
fn keys_popup_greys_export_and_import_with_reason_in_browser() {
    let mut app = rich_app(Platform::Browser);
    app.perform(Action::Setting(Setting::KeyBackup));
    assert!(matches!(app.modal, Some(Modal::Keys(_))));

    let (terminal, screen) = render(&mut app, 90, 30);
    assert!(screen.contains("Export keys…"), "{screen}");
    assert!(screen.contains("Import keys…"), "{screen}");
    // The reason wraps across lines inside the 70-column dialog; collapse frame
    // borders and whitespace to verify the exact sentence.
    let collapsed: String = screen
        .replace(['"', '│'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(collapsed.contains(BROWSER_KEYS_UNAVAILABLE), "{screen}");
    assert!(
        !collapsed.contains("keys: Not available"),
        "Keys popup body should not have two colons:\n{screen}"
    );
    assert!(!screen.contains("e export"), "{screen}");

    // Export and Import buttons are drawn with muted (greyed) foreground style.
    let export_rect = app
        .hits
        .rect_of(HitId::Do(Action::Devices(Click::Export)))
        .expect("Export keys button");
    let import_rect = app
        .hits
        .rect_of(HitId::Do(Action::Devices(Click::Import)))
        .expect("Import keys button");
    let muted_fg = app.theme.style(Role::Muted).fg;
    assert_eq!(
        Some(
            terminal
                .backend()
                .buffer()
                .cell((export_rect.x + 1, export_rect.y))
                .unwrap()
                .fg
        ),
        muted_fg
    );
    assert_eq!(
        Some(
            terminal
                .backend()
                .buffer()
                .cell((import_rect.x + 1, import_rect.y))
                .unwrap()
                .fg
        ),
        muted_fg
    );

    // Clicking or pressing `e`/`i` refuses with the reason and stays on Status.
    click(&mut app, export_rect.x, export_rect.y);
    assert!(matches!(
        app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Status)
    ));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some(BROWSER_KEYS_UNAVAILABLE)
    );

    app.toast = None;
    key(&mut app, KeyCode::Char('i'));
    assert!(matches!(
        app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Status)
    ));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some(BROWSER_KEYS_UNAVAILABLE)
    );

    // Tab skips Export and Import in Browser: RecoveryKey, Catch, Cancel.
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on first Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::RecoveryKey);
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on second Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::Catch);
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on third Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::Cancel);

    // In Browser palette, Export and Import are present but disabled with reason.
    let palette = Palette::open(app.palette_context());
    for click in [Click::Export, Click::Import] {
        let entry = palette
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::Devices(click)))
            .expect("key file entry in palette");
        assert!(!entry.enabled);
        assert!(
            entry
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("not available in the browser"))
        );
    }

    // On Terminal, Tab reaches Export (3rd Tab) and `e` opens ExportForm as before.
    let mut term_app = rich_app(Platform::Terminal);
    term_app.perform(Action::Setting(Setting::KeyBackup));
    key(&mut term_app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = term_app.modal else {
        panic!("Terminal Keys modal unexpectedly closed on first Tab");
    };
    assert_eq!(k.focused(term_app.verify.security), Click::RecoveryKey);
    key(&mut term_app, KeyCode::Tab);
    key(&mut term_app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = term_app.modal else {
        panic!("Terminal Keys modal unexpectedly closed on third Tab");
    };
    assert_eq!(k.focused(term_app.verify.security), Click::Export);
    key(&mut term_app, KeyCode::Char('e'));
    assert!(matches!(
        term_app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Export(_))
    ));
}
