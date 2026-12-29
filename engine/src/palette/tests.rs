use super::actions::{action_enabled, action_meta};
use super::*;
use crate::action::{Dir, Pane};
use crate::app::ComposeMode;
use crate::input::{KeyCode, KeyModifiers};
use crate::keymap;
use crate::modal::Setting;
use crate::model::SpaceUnread;
use crate::platform::Platform;

#[test]
fn what_a_pick_is_about_is_safe_to_show() {
    let pick = Pick::ToSpace {
        room_id: "!rats:example.org".into(),
        room_name: "Ra\u{1b}[2Jts\u{202e}".into(),
        back: None,
    };
    assert_eq!(pick.about(), ("Room: ", "Ra[2Jts".to_owned()));
    assert_eq!(pick.nothing(), "no matching spaces");
}

/// They are a part of the room's window, which does not say so in its name. Found on a
/// phone: nothing came up for any of these.
#[test]
fn the_rooms_settings_are_found_by_what_they_are_called() {
    for query in ["room settings", "guest", "access", "public directory"] {
        let mut p = Palette::open(sample_context());
        p.set_query(query.into());
        assert!(
            p.filtered
                .iter()
                .any(|at| p.entries[*at].target == Target::Action(Action::RoomInfo)),
            "{query}"
        );
    }
}

fn sample_context() -> PaletteContext {
    PaletteContext {
        platform: Platform::Terminal,
        focus: Pane::Composer,
        compose_mode: ComposeMode::Normal,
        in_invite: false,
        in_knock: false,
        thread_open: false,
        has_room: true,
        chat_closed: false,
        viewer_saves: false,
        has_messages: true,
        can_edit_last: true,
        open_unread: Some(false),
        connected: false,
        own_display_name: None,
        setting_values: Setting::ALL
            .iter()
            .map(|setting| (*setting, format!("{setting:?} as it is")))
            .collect(),
        browser_voice: false,
        record_refused: None,
        push_when_closed: "not available",
        push_switchable: false,
        no_summary: Some("set summary_command first"),
        may_not_invite: false,
        recording: false,
        can_play_voice_note: false,
        playing_voice_note: false,
        audio: AudioCaps::default(),
        notes: NoteCaps::default(),
        connection: "demo data",
        recovery_set_up_refused: Some("status not known yet"),
        recovery_reset_refused: Some("status not known yet"),
        catch_refused: Some("status not known yet"),
        add_device_refused: None,
        target: Some(("rust".to_owned(), crate::model::RoomKind::Room)),
        update_offer: false,
        has_crash_note: false,
        notice_waits: false,
        worker_can_restart: false,
        can_open_call: false,
        ringing_call: false,
        identity: None,
        own_replaced: false,
        has_last_room: false,
        has_successor: false,
        has_predecessor: false,
        wanted_theme: "rat-dark".to_owned(),
        theme_dark: None,
        theme_light: None,
        themes: vec![
            "rat-dark".to_owned(),
            "gruvbox-dark".to_owned(),
            "nord".to_owned(),
        ],
        filter_unread: false,
        filter_people: false,
        all_spaces_unread: SpaceUnread::default(),
        all_spaces_active: true,
        spaces: Vec::new(),
        space_facts: SpaceFacts::default(),
        rooms: vec![
            RoomItem {
                id: "!rust:x".to_owned(),
                name: "rust".to_owned(),
                unread: 0,
                active: true,
            },
            RoomItem {
                id: "!rat:x".to_owned(),
                name: "matrix-rat".to_owned(),
                unread: 0,
                active: false,
            },
            RoomItem {
                id: "!bob:x".to_owned(),
                name: "bob".to_owned(),
                unread: 2,
                active: false,
            },
            RoomItem {
                id: "!design:x".to_owned(),
                name: "design".to_owned(),
                unread: 5,
                active: false,
            },
        ],
        selection: MessageCaps::default(),
        keymap: keymap::Keymap::default(),
    }
}

#[test]
fn the_palette_and_what_it_is_made_of_keep_names_and_ids_out_of_debug() {
    let mut ctx = sample_context();
    ctx.connected = true;
    ctx.own_display_name = Some("Alice Secret".into());
    ctx.setting_values = vec![
        (Setting::Logout, "@alice:secret.example.org".into()),
        (Setting::DownloadDir, "/home/alice/secret-downloads".into()),
        (Setting::SkinTone, "👋🏾 MediumDark".into()),
    ];
    ctx.wanted_theme = "alice-secret-theme".into();
    ctx.theme_dark = Some("alice-secret-dark".into());
    ctx.theme_light = Some("alice-secret-light".into());
    ctx.themes.push("alice-secret-theme".into());
    ctx.target = Some(("Secret Room".into(), crate::model::RoomKind::Room));
    ctx.rooms.push(RoomItem {
        id: "!secret-room:example.org".into(),
        name: "Secret Room".into(),
        unread: 1,
        active: false,
    });
    ctx.spaces.push(SpaceItem {
        index: 0,
        id: "!secret-space:example.org".into(),
        name: "Secret Space".into(),
        unread: SpaceUnread::default(),
        active: false,
    });
    ctx.space_facts.selected = Some(("Secret Space".into(), true));
    let mut palette = Palette::open(ctx.clone());
    palette.query.set("secret");
    let forward = Palette::open_forward(
        &ctx.rooms,
        ForwardTarget {
            from_room_id: "!secret-room:example.org".into(),
            event_id: "$secret-event:example.org".into(),
            preview: "the secret plans".into(),
        },
    );
    // Entries for the secret room, space and theme are there, and say nothing.
    let entries: Vec<String> = palette.entries.iter().map(|e| format!("{e:?}")).collect();
    assert!(entries.iter().any(|e| e.contains("Room")));
    assert!(entries.iter().any(|e| e.contains("Space")));
    assert!(entries.iter().any(|e| e.contains("Theme")));
    let shown = format!(
        "{ctx:?} {palette:?} {forward:?} {entries:?} {:?} {:?}",
        ctx.rooms, ctx.spaces
    );
    for private in ["secret", "Secret", "alice", "Alice", "/home", "MediumDark"] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
}

#[test]
fn includes_all_entry_sources_and_excludes_cursor_noise() {
    let p = Palette::open(sample_context());
    let titles: Vec<&str> = p.entries.iter().map(|e| e.title.as_str()).collect();
    // Actions
    assert!(titles.contains(&"Settings"));
    assert!(titles.contains(&"Find a room"));
    assert!(titles.contains(&"Reply to selected message"));
    // Movement/cursor noise and room-stepping actions are excluded.
    assert!(!p.entries.iter().any(|e| matches!(
        e.target,
        Target::Action(
            Action::OpenPalette
                | Action::FocusNext
                | Action::FocusPrev
                | Action::FocusDir(Dir::Left)
                | Action::PageUp
                | Action::SidebarUp
                | Action::SelectOlder
                | Action::RoomPrev
                | Action::RoomNext
                | Action::Send
        )
    )));
    // "Line break" is offered where the composer has the focus (sample_context).
    assert_eq!(
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::Newline))
            .count(),
        1
    );
    // Deduplication: ToggleHelp once as Action, Open once, FocusRoomFilter once.
    assert_eq!(
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::ToggleHelp))
            .count(),
        1
    );
    assert_eq!(
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::Open))
            .count(),
        1
    );
    assert_eq!(
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::FocusRoomFilter))
            .count(),
        1
    );
    // Thread, attach, rooms, settings, themes
    assert!(titles.contains(&"Open the message's thread"));
    assert!(titles.contains(&"Close thread"));
    assert!(titles.contains(&"Attach a file"));
    assert!(titles.contains(&"Go to bob"));
    assert!(titles.contains(&"Theme: nord"));
    assert!(titles.contains(&"Mouse"));
    assert!(titles.contains(&"Typing notices"));
    assert!(titles.contains(&"Read receipts"));
    assert!(titles.contains(&"Notifications"));
    assert!(titles.contains(&"Download folder"));
    assert!(titles.contains(&"Key bindings"));
    assert!(titles.contains(&"Encryption / Verify device"));
    assert!(titles.contains(&"Log out"));
}

/// "Line break" is in the palette only while the composer has the text focus: with
/// a phone's keyboard up that is the way to it (a long press there is the system's).
#[test]
fn line_break_is_offered_only_while_the_composer_has_the_focus() {
    let line_break = |ctx: PaletteContext| {
        let p = Palette::open(ctx);
        let entries: Vec<&Entry> = p
            .entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::Newline))
            .collect();
        let hint = entries.first().and_then(|e| e.hint.clone());
        let title = entries.first().map(|e| e.title.clone());
        (entries.len(), title, hint, {
            let mut p = p;
            p.query.set("line");
            p.on_query_changed();
            p.filtered
                .first()
                .map(|&i| p.entries[i].target == Target::Action(Action::Newline))
        })
    };
    let mut ctx = sample_context();
    ctx.platform = Platform::Browser;
    let (count, title, hint, first) = line_break(ctx.clone());
    assert_eq!(count, 1);
    assert_eq!(title.as_deref(), Some("Line break"));
    assert_eq!(hint.as_deref(), Some("Alt-Enter"));
    assert_eq!(first, Some(true), "\"line\" finds it first");

    let mut terminal = sample_context();
    terminal.platform = Platform::Terminal;
    let (count, _, hint, _) = line_break(terminal);
    assert_eq!(count, 1);
    assert_eq!(hint.as_deref(), Some("Shift-Enter"));

    for (focus, has_room, chat_closed) in [
        (Pane::Timeline, true, false),
        (Pane::Sidebar, true, false),
        (Pane::Composer, false, false),
        (Pane::Composer, true, true),
    ] {
        let mut ctx = ctx.clone();
        ctx.focus = focus;
        ctx.has_room = has_room;
        ctx.chat_closed = chat_closed;
        let (count, ..) = line_break(ctx);
        assert_eq!(count, 0, "{focus:?} room={has_room} closed={chat_closed}");
    }
}

/// A send of ours whose file was lost: no "Try sending again" and no Reply, which
/// could not help; a failed one that can be tried again keeps it.
#[test]
fn a_lost_send_is_not_tried_again() {
    let mut ctx = sample_context();
    ctx.focus = Pane::Timeline;
    ctx.selection = MessageCaps {
        has_selection: true,
        own: true,
        failed_retry: true,
        ..MessageCaps::default()
    };
    assert!(action_enabled(Action::Reply, &ctx));
    assert_eq!(
        action_meta(Action::Reply, "Reply", &ctx).0,
        "Try sending again"
    );
    ctx.selection.failed_retry = false;
    ctx.selection.send_lost = true;
    assert!(!action_enabled(Action::Reply, &ctx));
    assert_eq!(action_meta(Action::Reply, "Reply", &ctx).0, "Reply");
    let p = Palette::open(ctx);
    assert!(
        !p.entries
            .iter()
            .any(|entry| entry.enabled && entry.title.contains("Try sending again")),
        "no retry offered"
    );
}

/// The picture viewer's picture (one of the gallery's, say) is saved and opened
/// elsewhere with no message selected and no chat open; the rest about the chat
/// stays off.
#[test]
fn the_viewers_picture_is_saved_with_no_chat_open() {
    let mut ctx = sample_context();
    ctx.chat_closed = true;
    ctx.selection = MessageCaps::default();
    for viewer_saves in [false, true] {
        ctx.viewer_saves = viewer_saves;
        for action in [Action::Save, Action::OpenExternal] {
            assert_eq!(
                action_enabled(action, &ctx),
                viewer_saves,
                "{action:?} viewer={viewer_saves}"
            );
        }
        assert!(!action_enabled(Action::Reply, &ctx));
    }
}

/// The jumps to either end have Vim keys only: listed once without them, and once,
/// with the key, under the Vim preset.
#[test]
fn the_jumps_to_either_end_are_listed_once_with_their_vim_keys() {
    for (preset, keys) in [
        (keymap::Preset::Default, [None, None, None]),
        (keymap::Preset::Vim, [Some("g"), Some("g"), Some("G")]),
    ] {
        let mut ctx = sample_context();
        ctx.keymap = keymap::Keymap::from_preset(preset);
        let p = Palette::open(ctx);
        for (action, key) in [
            Action::JumpToOldest,
            Action::SidebarTop,
            Action::SidebarBottom,
        ]
        .into_iter()
        .zip(keys)
        {
            let listed: Vec<&Entry> = p
                .entries
                .iter()
                .filter(|e| e.target == Target::Action(action))
                .collect();
            assert_eq!(listed.len(), 1, "{preset:?} {action:?}");
            assert_eq!(listed[0].hint.as_deref(), key, "{preset:?} {action:?}");
        }
    }
}

#[test]
fn empty_query_places_enabled_actions_and_rooms_ahead_of_disabled_entries() {
    let mut ctx = sample_context();
    ctx.focus = Pane::Timeline;
    ctx.selection = MessageCaps {
        has_selection: true,
        can_edit: false,
        can_copy: true,
        can_save: false,
        can_open: false,
        can_open_thread: true,
        can_jump_to_reply: false,
        failed_retry: false,
        ..MessageCaps::default()
    };
    let p = Palette::open(ctx);
    let first_disabled = p
        .filtered
        .iter()
        .position(|&i| !p.entries[i].enabled)
        .expect("some actions are disabled");
    assert!(
        p.filtered[first_disabled..]
            .iter()
            .all(|&i| !p.entries[i].enabled)
    );
    // Contextual enabled Timeline actions come first.
    let top_titles: Vec<&str> = p.filtered[..5]
        .iter()
        .map(|&i| p.entries[i].title.as_str())
        .collect();
    assert!(top_titles.contains(&"Reply to selected message"));
    assert!(top_titles.contains(&"React with an emoji"));
    assert!(top_titles.contains(&"Copy text"));
    assert!(top_titles.contains(&"Open the message's thread"));
}

/// "Delete with a reason…" is there when Delete is, for our own messages only: we
/// delete someone else's message with a reason by Delete already.
#[test]
fn delete_with_a_reason_is_for_our_own_messages() {
    let enabled = |selection: MessageCaps, action: Action| -> bool {
        let mut ctx = sample_context();
        ctx.focus = Pane::Timeline;
        ctx.selection = selection;
        let p = Palette::open(ctx);
        p.entries
            .iter()
            .find(|e| e.target == Target::Action(action))
            .expect("entry present")
            .enabled
    };
    let ours = MessageCaps {
        has_selection: true,
        own: true,
        can_redact: true,
        ..MessageCaps::default()
    };
    assert!(enabled(ours, Action::DeleteWithReason));
    let theirs = MessageCaps { own: false, ..ours };
    assert!(enabled(theirs, Action::Delete));
    assert!(!enabled(theirs, Action::DeleteWithReason));
    // Not deletable (deleted, unsent, nothing selected): neither.
    let deleted = MessageCaps {
        can_redact: false,
        ..ours
    };
    assert!(!enabled(deleted, Action::Delete));
    assert!(!enabled(deleted, Action::DeleteWithReason));
    assert!(!enabled(MessageCaps::default(), Action::DeleteWithReason));
    // Found by what it does.
    let mut ctx = sample_context();
    ctx.selection = ours;
    let mut p = Palette::open(ctx);
    p.set_query("delete with a reason".into());
    assert_eq!(
        p.entry_at(0).map(|e| &e.target),
        Some(&Target::Action(Action::DeleteWithReason))
    );
}

#[test]
fn thread_attach_and_save_availability_follow_context() {
    let enabled = |p: &Palette, action: Action| -> bool {
        p.entries
            .iter()
            .find(|e| e.target == Target::Action(action))
            .expect("entry present")
            .enabled
    };

    let mut ctx = sample_context();
    let p = Palette::open(ctx.clone());
    assert!(!enabled(&p, Action::CloseThread));
    assert!(!enabled(&p, Action::OpenThread));
    assert!(!enabled(&p, Action::Save));
    assert!(enabled(&p, Action::Attach));

    // Inside a thread: CloseThread is enabled and ranked at top; OpenThread is disabled.
    ctx.thread_open = true;
    ctx.selection.has_selection = true;
    ctx.selection.can_save = true;
    ctx.selection.can_open_thread = false;
    let p = Palette::open(ctx.clone());
    assert!(enabled(&p, Action::CloseThread));
    assert!(!enabled(&p, Action::OpenThread));
    assert!(enabled(&p, Action::Save));
    assert_eq!(
        p.entry_at(0).map(|e| &e.target),
        Some(&Target::Action(Action::CloseThread))
    );

    // Recording is offered as attaching is, where the machine can record; where it
    // cannot, the entry is greyed and says why.
    assert!(enabled(&p, Action::RecordVoice));
    let title = |p: &Palette| -> String {
        p.entries
            .iter()
            .find(|e| e.target == Target::Action(Action::RecordVoice))
            .expect("entry present")
            .title
            .clone()
    };
    assert_eq!(title(&p), "Record a voice message");
    ctx.record_refused = Some("no microphone found");
    let p = Palette::open(ctx.clone());
    assert!(!enabled(&p, Action::RecordVoice));
    assert_eq!(title(&p), "Record a voice message (no microphone found)");
    ctx.record_refused = None;

    // While a recording runs, the entry says "Stop recording" and stays enabled
    // even if the recorder became unavailable or Edit mode is set.
    ctx.recording = true;
    ctx.record_refused = Some("no microphone found");
    ctx.compose_mode = ComposeMode::Edit(0);
    let p = Palette::open(ctx.clone());
    assert!(enabled(&p, Action::RecordVoice));
    assert_eq!(title(&p), "Stop recording");
    ctx.recording = false;
    ctx.record_refused = None;
    ctx.compose_mode = ComposeMode::Normal;

    // Waiting voice note playback follows context and flips label while playing.
    assert!(!enabled(&p, Action::PlayVoiceNote));
    ctx.can_play_voice_note = true;
    let p = Palette::open(ctx.clone());
    assert!(enabled(&p, Action::PlayVoiceNote));
    let voice_play_title = |p: &Palette| -> String {
        p.entries
            .iter()
            .find(|e| e.target == Target::Action(Action::PlayVoiceNote))
            .expect("entry present")
            .title
            .clone()
    };
    assert_eq!(voice_play_title(&p), "Listen to waiting voice message");
    ctx.can_play_voice_note = false;
    ctx.playing_voice_note = true;
    let p = Palette::open(ctx.clone());
    assert!(enabled(&p, Action::PlayVoiceNote));
    assert_eq!(voice_play_title(&p), "Stop waiting voice message");
    ctx.playing_voice_note = false;

    // Editing disables Attach; invite rooms also disable Attach.
    ctx.thread_open = false;
    ctx.compose_mode = ComposeMode::Edit(0);
    let p = Palette::open(ctx.clone());
    assert!(!enabled(&p, Action::Attach));
    assert!(!enabled(&p, Action::RecordVoice));

    ctx.compose_mode = ComposeMode::Normal;
    ctx.in_invite = true;
    let p = Palette::open(ctx);
    assert!(!enabled(&p, Action::Attach));
}

#[test]
fn room_queries_rank_matching_room_first() {
    let mut p = Palette::open(sample_context());
    p.set_query("design".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Go to design")
    );

    p.set_query("matrix".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Go to matrix-rat")
    );

    p.set_query("bob".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Go to bob")
    );
}

#[test]
fn fuzzy_query_matches_themes_settings_and_key_hints() {
    let mut p = Palette::open(sample_context());
    p.set_query("gruv".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Theme: gruvbox-dark")
    );

    p.set_query("receipts".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Read receipts")
    );

    p.set_query("logout".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Log out")
    );
    assert!(!p.selected_entry().unwrap().enabled);

    p.set_query("ctrl-k".into());
    assert_eq!(
        p.selected_entry().map(|e| e.title.as_str()),
        Some("Find a room")
    );
}

#[test]
fn no_spurious_cross_field_fuzzy_matches() {
    let mut p = Palette::open(sample_context());
    p.set_query("rat".into());
    let titles: Vec<&str> = p
        .filtered
        .iter()
        .map(|&i| p.entries[i].title.as_str())
        .collect();
    assert!(titles.contains(&"Go to matrix-rat"));
    assert!(titles.contains(&"Theme: rat-dark"));
    assert!(!titles.contains(&"Go to rust"));
    assert!(!titles.contains(&"Room list"));
    assert!(!titles.contains(&"Emoji picker"));
}

#[test]
fn room_entries_name_their_room_and_follow_what_it_is() {
    let title = |palette: &Palette, start: &str| {
        let entry = palette
            .entries
            .iter()
            .find(|e| e.title.starts_with(start))
            .unwrap_or_else(|| panic!("no entry starts with {start:?}"));
        (entry.title.clone(), entry.enabled)
    };
    // A room: everything is on, and says which room.
    let palette = Palette::open(sample_context());
    assert_eq!(title(&palette, "Leave"), ("Leave rust…".to_owned(), true));
    assert_eq!(
        title(&palette, "Invite someone"),
        ("Invite someone to rust…".to_owned(), true)
    );
    assert!(title(&palette, "Favourite on/off for rust").1);
    assert!(title(&palette, "Low priority on/off for rust").1);
    assert!(title(&palette, "Room info").1);
    // An invitation can be looked at and declined, nothing else.
    let mut ctx = sample_context();
    ctx.target = Some(("Party".to_owned(), crate::model::RoomKind::Invite));
    let palette = Palette::open(ctx);
    assert_eq!(
        title(&palette, "Decline"),
        ("Decline the invitation to Party…".to_owned(), true)
    );
    assert!(!title(&palette, "Invite someone to Party").1);
    assert!(!title(&palette, "Favourite on/off for Party").1);
    assert!(!title(&palette, "Low priority on/off for Party").1);
    assert!(title(&palette, "Room info").1);
    // A pending knock can be looked at and withdrawn, nothing else.
    let mut ctx = sample_context();
    ctx.target = Some(("Club".to_owned(), crate::model::RoomKind::Knock));
    let palette = Palette::open(ctx);
    assert_eq!(
        title(&palette, "Withdraw join request"),
        ("Withdraw join request for Club…".to_owned(), true)
    );
    assert!(!title(&palette, "Invite someone to Club").1);
    assert!(title(&palette, "Room info").1);
    // No room to act on (even with one open behind a filtered list): all off.
    let mut ctx = sample_context();
    ctx.target = None;
    let palette = Palette::open(ctx);
    for start in [
        "Leave",
        "Invite someone",
        "Favourite on/off",
        "Low priority on/off",
        "Room info",
    ] {
        assert!(!title(&palette, start).1, "{start}");
    }
    // The ways to a new chat or room need no room at all.
    for start in [
        "Join a room",
        "Start a direct chat",
        "Create a room",
        "New chat or room",
    ] {
        assert!(title(&palette, start).1, "{start}");
    }
    // A long name does not push the rest of the row out.
    let mut ctx = sample_context();
    ctx.target = Some(("x".repeat(200), crate::model::RoomKind::Room));
    let palette = Palette::open(ctx);
    assert!(title(&palette, "Leave").0.chars().count() < 50);
}

#[test]
fn spaces_and_filter_entries_reflect_state_and_counts() {
    let mut ctx = sample_context();
    ctx.filter_unread = true;
    ctx.filter_people = false;
    ctx.all_spaces_unread = SpaceUnread {
        unread: true,
        notifications: 7,
        mention: false,
    };
    ctx.all_spaces_active = false;
    ctx.spaces = vec![
        SpaceItem {
            index: 0,
            id: "!work:x".into(),
            name: "Work".into(),
            unread: SpaceUnread {
                unread: true,
                notifications: 5,
                mention: true,
            },
            active: true,
        },
        SpaceItem {
            index: 1,
            id: "!fun:x".into(),
            name: "Work › Fun".into(),
            unread: SpaceUnread {
                unread: true,
                notifications: 0,
                mention: false,
            },
            active: false,
        },
    ];

    let p = Palette::open(ctx);
    let unread_entry = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::FilterUnread))
        .unwrap();
    assert_eq!(unread_entry.title, "Filter: Unread only (on)");
    let people_entry = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::FilterPeople))
        .unwrap();
    assert_eq!(people_entry.title, "Filter: People only");

    let all_space = p
        .entries
        .iter()
        .find(|e| e.target == Target::Space(None))
        .unwrap();
    assert_eq!(all_space.category, Category::Space);
    assert_eq!(all_space.hint.as_deref(), Some("7 unread"));

    let work = p
        .entries
        .iter()
        .find(|e| e.target == Target::Space(Some((0, "!work:x".into()))))
        .unwrap();
    assert_eq!(work.hint.as_deref(), Some("5 unread · @ · current"));

    let fun = p
        .entries
        .iter()
        .find(|e| e.target == Target::Space(Some((1, "!fun:x".into()))))
        .unwrap();
    assert_eq!(fun.hint.as_deref(), Some("unread"));
}

#[test]
fn withdraw_knock_is_listed_once_whether_bound_or_not() {
    let count_withdraw = |p: &Palette| -> Vec<(Option<String>, bool, u8)> {
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(Action::WithdrawKnock))
            .map(|e| (e.hint.clone(), e.enabled, e.empty_group))
            .collect()
    };

    let mut ctx = sample_context();
    ctx.in_knock = true;
    assert_eq!(
        count_withdraw(&Palette::open(ctx.clone())),
        vec![(None, true, 0)]
    );

    let (code, mods) = keymap::parse_key(keymap::Context::Global, "F10").unwrap();
    ctx.keymap
        .apply_rebind(keymap::Context::Global, Action::WithdrawKnock, code, mods);
    assert_eq!(
        count_withdraw(&Palette::open(ctx.clone())),
        vec![(Some("F10".to_owned()), true, 0)]
    );

    ctx.in_knock = false;
    assert_eq!(
        count_withdraw(&Palette::open(ctx)),
        vec![(Some("F10".to_owned()), false, 5)]
    );
}

#[test]
fn bound_leave_invite_and_cancel_compose_stay_single_and_follow_state() {
    let entries_of = |p: &Palette, action: Action| -> Vec<(String, Option<String>, bool)> {
        p.entries
            .iter()
            .filter(|e| e.target == Target::Action(action))
            .map(|e| (e.title.clone(), e.hint.clone(), e.enabled))
            .collect()
    };

    let mut ctx = sample_context();
    let (f8, m8) = keymap::parse_key(keymap::Context::Global, "F8").unwrap();
    let (f9, m9) = keymap::parse_key(keymap::Context::Global, "F9").unwrap();
    let (f10, m10) = keymap::parse_key(keymap::Context::Composer, "F10").unwrap();
    ctx.keymap
        .apply_rebind(keymap::Context::Global, Action::LeaveRoom, f8, m8);
    ctx.keymap
        .apply_rebind(keymap::Context::Global, Action::InviteUser, f9, m9);
    ctx.keymap
        .apply_rebind(keymap::Context::Composer, Action::CancelCompose, f10, m10);

    // Joined room, normal compose: Leave and Invite appear once with their key;
    // CancelCompose is absent and disabled.
    let p = Palette::open(ctx.clone());
    assert_eq!(
        entries_of(&p, Action::LeaveRoom),
        vec![("Leave rust…".to_owned(), Some("F8".to_owned()), true)]
    );
    assert_eq!(
        entries_of(&p, Action::InviteUser),
        vec![(
            "Invite someone to rust…".to_owned(),
            Some("F9".to_owned()),
            true
        )]
    );
    assert!(entries_of(&p, Action::CancelCompose).is_empty());
    assert!(action_enabled(Action::LeaveRoom, &ctx));
    assert!(action_enabled(Action::InviteUser, &ctx));
    assert!(!action_enabled(Action::CancelCompose, &ctx));

    // Where nobody but moderators may invite, it says so.
    let mut refused = ctx.clone();
    refused.may_not_invite = true;
    let p = Palette::open(refused.clone());
    assert_eq!(
        entries_of(&p, Action::InviteUser),
        vec![(
            "Invite someone to rust… (not allowed)".to_owned(),
            Some("F9".to_owned()),
            false
        )]
    );
    assert!(!action_enabled(Action::InviteUser, &refused));

    // Pending invite + replying: Invite is disabled, Leave stays enabled (decline),
    // CancelCompose appears once as "Cancel reply".
    let mut invite = ctx.clone();
    invite.target = Some(("Party".to_owned(), crate::model::RoomKind::Invite));
    invite.compose_mode = ComposeMode::Reply(0);
    let p = Palette::open(invite.clone());
    assert_eq!(
        entries_of(&p, Action::LeaveRoom),
        vec![(
            "Decline the invitation to Party…".to_owned(),
            Some("F8".to_owned()),
            true
        )]
    );
    assert_eq!(
        entries_of(&p, Action::InviteUser),
        vec![(
            "Invite someone to Party…".to_owned(),
            Some("F9".to_owned()),
            false
        )]
    );
    assert_eq!(
        entries_of(&p, Action::CancelCompose),
        vec![("Cancel reply".to_owned(), Some("F10".to_owned()), true)]
    );
    assert!(action_enabled(Action::LeaveRoom, &invite));
    assert!(!action_enabled(Action::InviteUser, &invite));
    assert!(action_enabled(Action::CancelCompose, &invite));

    // Pending knock + editing: Invite stays disabled; CancelCompose appears once as
    // "Cancel edit".
    let mut knock = ctx.clone();
    knock.target = Some(("Club".to_owned(), crate::model::RoomKind::Knock));
    knock.compose_mode = ComposeMode::Edit(0);
    let p = Palette::open(knock.clone());
    assert_eq!(
        entries_of(&p, Action::InviteUser),
        vec![(
            "Invite someone to Club…".to_owned(),
            Some("F9".to_owned()),
            false
        )]
    );
    assert_eq!(
        entries_of(&p, Action::CancelCompose),
        vec![("Cancel edit".to_owned(), Some("F10".to_owned()), true)]
    );
    assert!(!action_enabled(Action::InviteUser, &knock));
    assert!(action_enabled(Action::CancelCompose, &knock));

    // No target room: Leave and Invite both appear once and are disabled.
    let mut none = ctx;
    none.target = None;
    let p = Palette::open(none.clone());
    assert_eq!(
        entries_of(&p, Action::LeaveRoom),
        vec![("Leave this room…".to_owned(), Some("F8".to_owned()), false)]
    );
    assert_eq!(
        entries_of(&p, Action::InviteUser),
        vec![(
            "Invite someone to this room…".to_owned(),
            Some("F9".to_owned()),
            false
        )]
    );
    assert!(entries_of(&p, Action::CancelCompose).is_empty());
    assert!(!action_enabled(Action::LeaveRoom, &none));
    assert!(!action_enabled(Action::InviteUser, &none));
    assert!(!action_enabled(Action::CancelCompose, &none));
}

#[test]
fn context_menu_is_greyed_on_timeline_without_selection_and_audio_stop_matches_label() {
    let mut ctx = sample_context();
    ctx.focus = Pane::Timeline;
    ctx.selection.has_selection = false;
    let p = Palette::open(ctx.clone());
    let menu = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::ContextMenu))
        .expect("ContextMenu present");
    assert!(!menu.enabled);
    assert!(menu.title.contains("no message is selected"));
    assert!(!p.audio_is_stop);

    // Selecting a message or focusing another pane re-enables ContextMenu cleanly.
    let mut selected = ctx.clone();
    selected.selection.has_selection = true;
    let p = Palette::open(selected);
    let menu = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::ContextMenu))
        .expect("ContextMenu present");
    assert!(menu.enabled);
    assert!(!menu.title.contains("no message is selected"));

    let mut sidebar = ctx.clone();
    sidebar.focus = Pane::Sidebar;
    let p = Palette::open(sidebar);
    let menu = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::ContextMenu))
        .expect("ContextMenu present");
    assert!(menu.enabled);

    // `audio_is_stop` mirrors the "Stop audio" label (active && (selected || !can_play)).
    let mut playing_no_can_play = ctx.clone();
    playing_no_can_play.audio.active = true;
    playing_no_can_play.audio.can_play = false;
    let p = Palette::open(playing_no_can_play);
    assert!(p.audio_is_stop);
    let play = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::PlayAudio))
        .expect("PlayAudio present");
    assert_eq!(play.title, "Stop audio");

    let mut playing_other_can_play = ctx;
    playing_other_can_play.audio.active = true;
    playing_other_can_play.audio.can_play = true;
    playing_other_can_play.audio.selected = false;
    let p = Palette::open(playing_other_can_play);
    assert!(!p.audio_is_stop);
    let play = p
        .entries
        .iter()
        .find(|e| e.target == Target::Action(Action::PlayAudio))
        .expect("PlayAudio present");
    assert_eq!(play.title, "Play voice or audio message");
}

/// The default keys, and one more for every action, as somebody may have set them.
fn a_key_for_every_action() -> keymap::Keymap {
    let mut keys = keymap::Keymap::default();
    for (at, spec) in (0..).zip(keymap::ACTIONS) {
        let letter = KeyCode::Char(char::from_u32(0x4e00 + at).unwrap());
        keys.apply_rebind(spec.default_context, spec.action, letter, KeyModifiers::ALT);
    }
    keys
}

/// Two states in which everything is on offer that is so only at times.
fn states_with_all_on_offer() -> [PaletteContext; 2] {
    let mut ctx = sample_context();
    ctx.spaces.push(SpaceItem {
        index: 0,
        id: "!work:x".to_owned(),
        name: "Work".to_owned(),
        unread: SpaceUnread::default(),
        active: true,
    });
    ctx.space_facts.selected = Some(("Work".to_owned(), true));
    ctx.compose_mode = ComposeMode::Reply(0);
    ctx.thread_open = true;
    ctx.ringing_call = true;
    ctx.identity = Some(crate::identity::Offer::Many(2));
    ctx.has_successor = true;
    ctx.has_predecessor = true;
    let mut invited = ctx.clone();
    invited.in_invite = true;
    invited.in_knock = true;
    [ctx, invited]
}

/// How often an action is in the palette.
fn times_listed(palette: &Palette, action: Action) -> usize {
    let entries = palette.entries.iter();
    entries
        .filter(|entry| entry.target == Target::Action(action))
        .count()
}

#[test]
fn no_action_is_listed_twice_whatever_has_a_key() {
    for keys in [keymap::Keymap::default(), a_key_for_every_action()] {
        for mut ctx in states_with_all_on_offer() {
            ctx.keymap = keys.clone();
            let palette = Palette::open(ctx);
            let twice: Vec<&str> = keymap::ACTIONS
                .iter()
                .filter(|spec| times_listed(&palette, spec.action) > 1)
                .map(|spec| spec.name)
                .collect();
            assert_eq!(twice, Vec::<&str>::new());
        }
    }
}

#[test]
fn an_action_is_found_by_the_same_words_with_a_key_of_its_own() {
    for keys in [keymap::Keymap::default(), a_key_for_every_action()] {
        let [mut ctx, mut invited] = states_with_all_on_offer();
        ctx.keymap = keys.clone();
        invited.keymap = keys;
        for (state, query, action) in [
            (&ctx, "fix typo", Action::EditLast),
            (&ctx, "exit thread", Action::CloseThread),
            (&ctx, "cross-signing", Action::StartVerification),
            (&invited, "reject invite", Action::DeclineInvite),
            (&invited, "cancel knock", Action::WithdrawKnock),
        ] {
            let mut palette = Palette::open(state.clone());
            palette.set_query(query.to_owned());
            let found = palette.selected_entry().map(|entry| entry.target.clone());
            assert_eq!(found, Some(Target::Action(action)), "{query}");
        }
    }
}

/// What the lists of actions in `palette/actions.rs` said, compared with the table.
#[test]
fn the_table_says_of_the_palette_what_its_lists_said() {
    use super::actions::{
        ActionInclusion, ELSEWHERE, WITHOUT_A_KEY, action_contextual, include_keymap_action,
    };
    use crate::action::table::{About, InPalette, action_spec, tests::every_action};
    let default_key = |action| keymap::DEFAULT.iter().any(|b| b.action == action);
    for action in every_action() {
        let facts = action.facts();
        // The entries that the key map and the list of those without a key provide.
        let by_key = include_keymap_action(action) == ActionInclusion::Include
            && !ELSEWHERE.contains(&action);
        let always = by_key && (default_key(action) || WITHOUT_A_KEY.contains(&action));
        let was = match (action_spec(action), by_key, always) {
            (Some(_), true, true) => "listed",
            (Some(_), true, false) => "with a key",
            (Some(_), false, _) => "not from here",
            // No key can be bound to it, so the lists were never asked.
            (None, _, _) => "not from here",
        };
        let is = match facts.palette {
            InPalette::Listed => "listed",
            InPalette::WithKey => "with a key",
            InPalette::Own | InPalette::Never => "not from here",
        };
        assert_eq!(is, was, "{action:?}");
        // Where `action_meta` had no words they stood at the entry, and so did those that were
        // used for declining a call (the next test looks at the entries).
        let words = action_meta(action, "", &sample_context()).1;
        if !words.is_empty() && action != Action::DeclineCall {
            assert_eq!(words, facts.words, "{action:?}");
        }
        // In the messages, those about the selected one stand at the top.
        let mut ctx = sample_context();
        ctx.focus = Pane::Timeline;
        ctx.identity = None;
        if by_key && facts.about == About::Message {
            assert!(action_contextual(action, &ctx), "{action:?}");
        }
    }
}

/// The entries themselves are found by the words of their row.
#[test]
fn every_entry_has_the_words_of_its_row() {
    use crate::action::table::InPalette;
    let mut seen = Vec::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for keys in [keymap::Keymap::default(), a_key_for_every_action()] {
            for mut ctx in states_with_all_on_offer() {
                ctx.platform = platform;
                ctx.keymap = keys.clone();
                ctx.update_offer = true;
                ctx.has_crash_note = true;
                ctx.notice_waits = true;
                ctx.worker_can_restart = true;
                for entry in Palette::open(ctx).entries {
                    let Target::Action(action) = entry.target else {
                        continue;
                    };
                    seen.push(action);
                    // These name what is behind them, and there are many.
                    let many = matches!(
                        action,
                        Action::Setting(_) | Action::Manage(_) | Action::Devices(_)
                    );
                    // It says "browser" there instead of "terminal".
                    let doctor = action == Action::Doctor && platform.is_browser();
                    if !many && !doctor {
                        assert_eq!(entry.aliases, action.facts().words, "{action:?}");
                    }
                }
            }
        }
    }
    // Everything that can stand there was looked at.
    for spec in keymap::ACTIONS {
        let shown = spec.action.facts().palette != InPalette::Never;
        assert_eq!(seen.contains(&spec.action), shown, "{}", spec.name);
    }
}
