use super::*;

#[test]
fn login_focus_cycles() {
    let mut form = LoginForm::new(None);
    assert_eq!(form.homeserver, "matrix.org");
    form.previous();
    assert_eq!(form.focus, LoginForm::CODE_BUTTON);
    assert!(form.field_mut().is_none());
    form.next();
    form.next();
    form.field_mut().unwrap().insert("a");
    assert_eq!(form.username, "a");
}

#[test]
fn a_setting_names_the_key_that_is_bound_and_none_where_there_is_none() {
    let platform = crate::platform::Platform::Terminal;
    let keys = |set: &str| {
        let config = crate::config::Config::parse(set).unwrap();
        Keymap::from_config(&config).0
    };
    // (The help has a key of its own for the messages and for the room list.)
    let help = ["global", "timeline", "sidebar"];
    for (setting, name, contexts, preset, before, after) in [
        (
            Setting::Theme,
            "cycle_theme",
            &["global"][..],
            "F3",
            "",
            " cycles this",
        ),
        (
            Setting::SearchHistory,
            "search_all",
            &["global"],
            "Ctrl-G",
            "so ",
            " finds them",
        ),
        (
            Setting::DownloadDir,
            "save",
            &["timeline"],
            "s",
            "Where ",
            " saves files",
        ),
        (
            Setting::AudioPlayer,
            "play_audio",
            &["timeline"],
            "x",
            "What ",
            " plays voice",
        ),
        (
            Setting::Keys,
            "help",
            &help,
            "F1",
            "(",
            " still opens the key overview)",
        ),
    ] {
        let hint = |key: &str| {
            let set = contexts
                .iter()
                .map(|context| format!("[keys.{context}]\n{name} = \"{key}\"\n"));
            setting.hint_with(platform, &keys(&set.collect::<String>()))
        };
        let hint_of_preset = setting.hint_with(platform, &keys(""));
        assert!(hint_of_preset.contains(&format!("{before}{preset}{after}")));
        assert!(hint("f9").contains(&format!("{before}F9{after}")));
        assert_eq!(hint("none"), setting.hint(), "{setting:?}");
    }
    let hint = |keys| Setting::PhoneEnter.hint_with(platform, &keys);
    assert!(hint(keys("")).contains("Alt then Enter"));
    let other = "[keys.composer]\nnewline = \"shift-enter\"";
    assert!(!hint(keys(other)).contains("Alt"));
}

#[test]
fn reauth_form_keeps_identity_fixed_and_redacts_secrets() {
    let pw_target = ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    let mut pw = LoginForm::reauth(pw_target, "Session expired".into());
    assert!(pw.is_reauth());
    assert!(pw.allows_password());
    assert!(!pw.allows_browser());
    assert_eq!(pw.focus, 2);
    // Fixed slots (Homeserver = 0, Account = 1) and Browser button = 4 cannot be focused.
    pw.focus_slot(0);
    assert_eq!(pw.focus, 2);
    pw.focus_slot(1);
    assert_eq!(pw.focus, 2);
    pw.focus_slot(LoginForm::BROWSER_BUTTON);
    assert_eq!(pw.focus, 2);
    // Typing edits only password; Tab cycles Password, Log in and Log out.
    pw.field_mut().unwrap().insert("secret_pw");
    assert!(!format!("{pw:?}").contains("secret_pw"));
    pw.next();
    assert_eq!(pw.focus, LoginForm::PASSWORD_BUTTON);
    assert!(pw.field_mut().is_none());
    pw.previous();
    assert_eq!(pw.focus, 2);
    assert_eq!(pw.homeserver, "https://example.org");
    assert_eq!(pw.username, "@alice:example.org");

    let browser_target = ReauthTarget {
        homeserver: "https://sso.example.org".into(),
        user_id: "@alice:sso.example.org".into(),
        device_id: "DEV2".into(),
        kind: ReauthKind::Browser,
        client_id: Some("cid-1".into()),
    };
    let mut br = LoginForm::reauth(browser_target, "Session expired".into());
    assert!(br.is_reauth());
    assert!(br.allows_browser());
    assert!(!br.allows_password());
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    assert!(br.field_mut().is_none());
    br.focus_slot(2);
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    // Its two buttons: the login, and "Log out".
    br.next();
    assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
    br.next();
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    br.previous();
    assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
    br.previous();
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
}

#[test]
fn debug_output_hides_secrets() {
    let mut form = LoginForm::new(None);
    form.password.set("hunter2");
    assert!(!format!("{form:?}").contains("hunter2"));
    assert!(!format!("{:?}", form.password).contains("hunter2"));
    let mut recovery = RecoveryForm::default();
    recovery.key.set("EsTc secret");
    assert!(!format!("{:?}", recovery.key).contains("secret"));
    assert!(!format!("{:?}", Modal::Recovery(recovery)).contains("secret"));
    let command = crate::matrix::MatrixCmd::LoginPassword {
        homeserver: "example.org".into(),
        username: "alice".into(),
        password: String::from("hunter2").into(),
    };
    assert!(!format!("{command:?}").contains("hunter2"));
}

/// Every kind of popup, each holding recognisable private things (typed text, ids,
/// names, paths, messages): none of them shows in `Debug`.
/// Strings the popups of [`every_popup`] hold that no `Debug` output may show.
const PRIVATE: &[&str] = &[
    "secret", "Secret", "alice", "Alice", "hunter2", "DEVHUSH", "/home/", "mxc:", "🐙",
];

/// One popup of every kind, each holding what it would hold in use (names, ids,
/// typed text, paths: see [`PRIVATE`]); for the privacy test and the test that
/// draws every popup at every small size (`ui::tests`).
pub(crate) fn every_popup() -> Vec<Modal> {
    use std::path::Path;

    use crate::model::{Message, PollAnswer, PollInfo, RoomKind, ThreadInfo};

    let typed = |text: &str| LineEdit::from(text);
    let secret = |text: &str| {
        let mut field = LineEdit::secret();
        field.set(text);
        field
    };

    let mut login = LoginForm::reauth(
        ReauthTarget {
            homeserver: "https://secret.example.org".into(),
            user_id: "@alice:secret.example.org".into(),
            device_id: "DEVHUSH".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        "The session of @alice:secret.example.org expired".into(),
    );
    login.password = secret("hunter2");
    login.error = Some("secret.example.org said no to @alice".into());
    login.browser_url = Some("https://secret.example.org/sso?alice".into());

    let recovery = RecoveryForm {
        key: secret("EsTc secret key"),
        error: Some("the key of alice is wrong".into()),
        ..RecoveryForm::default()
    };

    let mut emoji = EmojiPicker::for_reaction(0, "$secret-event:example.org".into());
    emoji.set_recent(&[
        crate::emoji::RecentEntry::Unicode {
            emoji: "🐙".into()
        },
        crate::emoji::RecentEntry::Custom {
            shortcode: "secretcat".into(),
            url: "mxc://secret.example.org/secretcat".into(),
        },
    ]);
    emoji.set_query("secret query".into());

    let settings = SettingsMenu {
        editing: Some(typed("/home/alice/secret-downloads")),
        ..SettingsMenu::default()
    };

    let mut verify = crate::verify::VerifyPopup::set_up();
    verify.password = Some(secret("hunter2"));

    let mut search = crate::app::search::SearchBar::default();
    search.query = typed("secret words");

    let mut palette = crate::palette::Palette::open_pick(
        &[crate::palette::PickItem {
            id: "!secret-room:example.org".into(),
            name: "Secret Room".into(),
            hint: Some("alice's".into()),
            category: crate::palette::Category::Room,
        }],
        crate::palette::Pick::IntoSpace {
            space_id: "!secret-space:example.org".into(),
            space_name: "Secret Space".into(),
            back: None,
        },
    );
    palette.query = typed("secret");

    let mut global = crate::app::global_search::GlobalSearch::new(1);
    global.query = typed("secret words");
    global.active_query = "secret words".into();
    global.note = Some("nothing for secret words".into());

    let mut new = crate::manage::NewPopup::new(crate::manage::Stage::Invite);
    new.user = typed("@alice:secret.example.org");
    new.dir_query = typed("#secret:example.org");
    new.room = Some(("!secret-room:example.org".into(), "Secret Room".into()));
    new.error = Some("secret.example.org refused".into());

    let info =
        crate::manage::InfoPopup::new("!secret-room:example.org", "Secret Room", RoomKind::Room);

    let user = crate::people::UserInfoPopup::new(
        "@alice:secret.example.org".into(),
        Some("!secret-room:example.org".into()),
        Some("Alice Secret".into()),
        None,
        false,
        0,
        1,
        1,
        true,
    );

    let profile = crate::matrix::OwnProfile {
        display_name: Some("Alice Secret".into()),
        avatar: Some("mxc://secret.example.org/face".into()),
        room_names: [("!secret-room:example.org".into(), Some("Alice".into()))].into(),
    };
    let own = crate::people::OwnProfilePopup::new(
        Some("@alice:secret.example.org".into()),
        Some(&profile),
    );

    let menu = crate::menu::Menu::new(
        crate::menu::Target::Room {
            id: "!secret-room:example.org".into(),
            kind: RoomKind::Room,
        },
        "Secret Room",
        vec![crate::menu::Item {
            label: "Alice Secret".into(),
            hint: "12:00".into(),
            run: None,
            confirm: None,
        }],
        crate::menu::Anchor::at(0, 0),
    )
    .unwrap();

    let mut keybinds = crate::keymap::Editor::new(&crate::keymap::Keymap::default());
    keybinds.feedback = Some((
        "Could not save /home/alice-secret/.config/matrix-rat/config.toml".into(),
        true,
    ));

    let ignored = IgnoredUsersPopup::new(&["@alice:secret.example.org".to_owned()]);

    let mut report = ReportForm::new(
        "!secret-room:example.org".into(),
        "$secret-event:example.org".into(),
        Some("@alice:secret.example.org".into()),
        "Alice Secret".into(),
        false,
    );
    report.reason.set("a secret reason");

    let pinned = PinnedPopup::open(
        "!secret-room:example.org".into(),
        "Secret Room".into(),
        true,
    );

    let mut ban = ReasonConfirmPopup::ban(
        "!secret-room:example.org".into(),
        "@alice:secret.example.org".into(),
        "Alice Secret".into(),
    );
    ban.reason.set("a secret reason");

    let sessions = crate::devices::SessionsPopup {
        stage: crate::devices::SessionStage::Rename(crate::devices::Rename {
            device_id: "DEVHUSH".into(),
            name: typed("alice's secret laptop"),
            request: None,
            error: Some("secret.example.org said no".into()),
        }),
        selected: Some("DEVHUSH".into()),
        ..crate::devices::SessionsPopup::default()
    };

    let mut export = crate::devices::ExportForm::new(Path::new("/home/alice/secret-keys.txt"));
    export.passphrase = secret("hunter2");
    let keys = crate::devices::KeysPopup {
        stage: crate::devices::KeysStage::Export(export),
        focus: None,
    };

    let poll_form = PollFormPopup::create("!secret-room:example.org".into(), "Secret question?");

    let poll = PollInfo {
        question: "Secret question?".into(),
        max_selections: 1,
        answers: vec![PollAnswer {
            id: "secret-answer".into(),
            text: "Secret answer".into(),
            votes: 1,
            own: true,
        }],
        ..PollInfo::default()
    };
    let poll_vote = PollVotePopup::from_poll(
        "!secret-room:example.org".into(),
        "$secret-poll:example.org".into(),
        &poll,
    );

    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "!secret-room:example.org".into(),
            name: "Secret Pack".into(),
            emojis: Vec::new(),
            stickers: vec![StickerItem {
                shortcode: "secretcat".into(),
                name: "Secret Cat".into(),
                url: "mxc://secret.example.org/cat".into(),
                pack_name: "Secret Pack".into(),
                dimensions: None,
                size: None,
                mime: None,
            }],
            ..crate::matrix::EmotePack::default()
        }],
    };
    let stickers = StickerPicker::new("!secret-room:example.org".into(), "secret", &catalog, false);

    let message = Message {
        id: "secret-id".into(),
        item: Some(crate::model::ItemRef::Event(
            "$secret-event:example.org".into(),
        )),
        sender: "Alice Secret".into(),
        sender_id: Some("@alice:secret.example.org".into()),
        body: "the secret plans".into(),
        ..Message::default()
    };
    let details = crate::details::DetailsPopup::new(&message, true, true, 1);

    let threads = ThreadsPopup::new(
        "!secret-room:example.org".into(),
        "Secret Room".into(),
        1,
        vec![ThreadInfo {
            root: "$secret-root:example.org".into(),
            sender: "Alice Secret".into(),
            text: "a secret thread".into(),
            replies: 2,
            latest_sender: Some("Alice".into()),
            latest_when: Some("12:00".into()),
            unread: true,
            mine: false,
        }],
        false,
    );

    let mut keywords = crate::keywords::KeywordsPopup::new(Some((vec!["secretword".into()], 1)));
    keywords.input.set("another secret");

    let mut saved = crate::saved::SavedPopup::form(crate::saved::RemindForm::new(
        "!secret-room:example.org".into(),
        "$secret-event:example.org".into(),
        true,
    ));
    if let crate::saved::Stage::Remind(form) = &mut saved.stage {
        form.input.set("secret typing");
    }
    saved.put_details(crate::saved::SavedDetails {
        room_id: "!secret-room:example.org".into(),
        event_id: "$secret-event:example.org".into(),
        sender: "Alice Secret".into(),
        sender_id: Some("@alice:example.org".into()),
        snippet: "a secret text".into(),
        text: crate::saved::SavedText::Text,
    });

    let quick_react = QuickReactPopup::new(
        crate::menu::MessageRef {
            room_id: "!secret-room:example.org".into(),
            thread: None,
            id: "$secret-event:example.org".into(),
            index: 0,
            state: crate::model::SendState::Sent,
            kind: crate::model::MsgKind::Text,
            on_server: true,
            pinned: false,
        },
        crate::emoji::resolve_quick_reactions(None, crate::emoji::SkinTone::Default),
        crate::menu::Anchor::at(4, 4),
    );

    let popups = [
        Modal::Saved(saved),
        Modal::Login(login),
        Modal::Recovery(recovery),
        Modal::Emoji(emoji),
        Modal::QuickReact(quick_react),
        Modal::Settings(settings),
        Modal::Verify(verify),
        Modal::Search(search),
        Modal::Palette(palette),
        Modal::GlobalSearch(global),
        Modal::New(Box::new(new)),
        Modal::RoomInfo(Box::new(info)),
        Modal::UserInfo(Box::new(user)),
        Modal::OwnProfile(own),
        Modal::Menu(menu),
        Modal::Keybinds(keybinds),
        Modal::IgnoredUsers(ignored),
        Modal::Report(report),
        Modal::Pinned(pinned),
        Modal::ReasonConfirm(ban),
        Modal::Sessions(Box::new(sessions)),
        Modal::Keys(Box::new(keys)),
        Modal::PollForm(poll_form),
        Modal::PollVote(poll_vote),
        Modal::Stickers(stickers),
        Modal::Details(Box::new(details)),
        Modal::Threads(threads),
        Modal::Keywords(keywords),
        Modal::Identities(crate::identity::IdentitiesPopup::default()),
        Modal::Doctor(Box::new(
            crate::doctor::Popup::new(&crate::doctor::sample()),
        )),
        Modal::Collect(crate::app::collect::Popup::Archive(
            crate::app::collect::ArchivePopup {
                room_id: "!secret-room:example.org".into(),
                room_name: "Secret Room".into(),
                held: Some(12),
                selected: 0,
                dir: "/home/alice/secret-archives".into(),
                file_name: "Secret Room 2026-12-16.md".into(),
                stage: crate::app::collect::ArchiveStage::Asking,
            },
        )),
        Modal::Collect(crate::app::collect::Popup::CatchUp(
            crate::app::collect::CatchUpPopup {
                room_name: "Secret Room".into(),
                program: "secret-summariser".into(),
                last: None,
                stage: crate::app::collect::CatchUpStage::Done {
                    summary: "Alice told the secret plans.\nThen nothing.".into(),
                    messages: 2,
                    cut: false,
                    of: crate::app::collect::Of::Unread,
                },
                lines: crate::scroll::Text::default(),
            },
        )),
        Modal::Gallery(Box::new(crate::gallery::GalleryPopup::new(
            "!secret-room:example.org".into(),
            "Secret Room".into(),
            [
                ("$secret-picture:example.org", crate::gallery::Kind::Picture),
                ("$secret-file:example.org", crate::gallery::Kind::File),
            ]
            .into_iter()
            .enumerate()
            .map(|(at, (id, kind))| crate::gallery::Item {
                id: id.into(),
                kind,
                name: "the secret plans.png".into(),
                size: Some(123_456),
                sender: "Alice Secret".into(),
                sent_at: Some(1_800_000_000_000 + at as u64),
                time: "12:00".into(),
                date: Some(jiff::civil::date(2027, 1, 15)),
                day: "Yesterday".into(),
                image: None,
                file: None,
            })
            .collect(),
            crate::gallery::Walk::Start,
        ))),
        Modal::Toast(ToastPopup::unasked(
            "alice said a secret thing that did not fit on one row",
        )),
        Modal::CrashNote(CrashNotePopup::new(
            crate::crash::CrashNote::parse(&crate::crash::format_note(
                crate::platform::Platform::Terminal,
                crate::crash::CrashPart::Ui,
                Some("717c556 (release)"),
                Some("x86_64-unknown-linux-gnu"),
                Some("engine/src/ui/timeline.rs"),
                Some(412),
                Some(1_797_430_925),
            ))
            .expect("valid crash note fixture"),
        )),
    ];
    // A new kind of popup is added above: the names here are all there are.
    let kinds: std::collections::BTreeSet<&str> = popups.iter().map(kind).collect();
    assert_eq!(kinds.len(), KINDS, "a kind of popup is missing");
    popups.into()
}

/// How many kinds of popup [`kind`] names.
const KINDS: usize = 34;

/// The kind of `modal`, matched without a wildcard: a new kind breaks the build here
/// until [`every_popup`] has one of it (and [`KINDS`] counts it).
fn kind(modal: &Modal) -> &'static str {
    match modal {
        Modal::Login(_) => "Login",
        Modal::Recovery(_) => "Recovery",
        Modal::Emoji(_) => "Emoji",
        Modal::QuickReact(_) => "QuickReact",
        Modal::Settings(_) => "Settings",
        Modal::Verify(_) => "Verify",
        Modal::Search(_) => "Search",
        Modal::Palette(_) => "Palette",
        Modal::GlobalSearch(_) => "GlobalSearch",
        Modal::New(_) => "New",
        Modal::RoomInfo(_) => "RoomInfo",
        Modal::UserInfo(_) => "UserInfo",
        Modal::OwnProfile(_) => "OwnProfile",
        Modal::Menu(_) => "Menu",
        Modal::Keybinds(_) => "Keybinds",
        Modal::IgnoredUsers(_) => "IgnoredUsers",
        Modal::Report(_) => "Report",
        Modal::Pinned(_) => "Pinned",
        Modal::ReasonConfirm(_) => "ReasonConfirm",
        Modal::Sessions(_) => "Sessions",
        Modal::Keys(_) => "Keys",
        Modal::PollForm(_) => "PollForm",
        Modal::PollVote(_) => "PollVote",
        Modal::Stickers(_) => "Stickers",
        Modal::Details(_) => "Details",
        Modal::Threads(_) => "Threads",
        Modal::Keywords(_) => "Keywords",
        Modal::Identities(_) => "Identities",
        Modal::Doctor(_) => "Doctor",
        Modal::Saved(_) => "Saved",
        Modal::Collect(_) => "Collect",
        Modal::Gallery(_) => "Gallery",
        Modal::Toast(_) => "Toast",
        Modal::CrashNote(_) => "CrashNote",
    }
}

#[test]
fn no_popup_shows_what_it_holds_in_debug() {
    for popup in &every_popup() {
        let shown = format!("{popup:?}");
        for private in PRIVATE {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }
}

#[test]
fn picker_navigation_stays_in_bounds() {
    let mut picker = EmojiPicker::default();
    picker.step(-1);
    assert_eq!(picker.selected, 0);
    picker.step(-(picker.columns as isize));
    assert_eq!(picker.selected, 0);
    picker.step(picker.columns as isize);
    assert_eq!(picker.selected, picker.columns);
    picker.set_query("rat".into());
    assert_eq!(picker.selected, 0);
    assert!(picker.is_searching());
    assert!(picker.sections().is_empty());
    assert_eq!(
        picker.selected(),
        Some(Pick::Unicode(emojis::get("🐀").unwrap()))
    );
    picker.step(1_000_000);
    assert_eq!(picker.selected, 0);
    picker.set_query("zzzzqqqq".into());
    picker.step(1);
    assert!(picker.selected().is_none());
    picker.scroll_by(5);
    assert_eq!(picker.scroll, 0);
}

#[test]
fn the_picker_offers_custom_emoji_grouped_by_pack_with_section_headers() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "user".into(),
            name: "Blobs".into(),
            room_id: Some("!r:example.org".into()),
            state_key: Some("blobs_key".into()),
            is_enabled_globally: true,
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
        }],
    };
    let mut picker = EmojiPicker::for_reaction(0, "$m".into());
    picker.set_custom(&catalog);
    // Pack section header comes first, then 4 custom emoji, then SMILEYS & EMOTION header.
    let sec0 = &picker.sections()[0];
    assert_eq!(sec0.category, crate::emoji::EmojiCategory::Custom);
    assert_eq!(sec0.title, "BLOBS");
    assert!(sec0.is_custom_pack);
    assert_eq!(sec0.range, 0..4);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", true))
    );
    let custom: Vec<&str> = (0..4)
        .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
        .collect();
    assert_eq!(custom, ["blob", "blobcat", "partyblob", "blobwave"]);
    assert!(matches!(picker.results[4], Pick::Unicode(_)));
    assert_eq!(
        picker.sections()[1].category,
        crate::emoji::EmojiCategory::SmileysAndEmotion
    );
    assert_eq!(picker.sections()[1].title, "SMILEYS & EMOTION");

    // Row 0 = BLOBS header, rows 1-2 = 3 custom + 1 custom, row 3 = SMILEYS header, row 4 = Unicode.
    assert_eq!(picker.cell_of(0), Some((1, 0, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(2), Some((1, 28, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(3), Some((2, 0, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(4), Some((4, 0, EMOJI_CELL)));
    let cells = picker.cells(1..3);
    assert_eq!(cells.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 1, 2, 3]);

    // Down/Up skip section header rows cleanly while keeping the column goal (`2 * 14 = 28`).
    picker.selected = 2;
    picker.step_rows(1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 13);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);

    // Typed: flat fuzzy-ranked search with custom emoji first.
    picker.set_query("blob".into());
    assert!(picker.is_searching());
    assert!(picker.sections().is_empty());
    let found: Vec<&str> = (0..4)
        .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
        .collect();
    assert_eq!(found, ["blob", "blobcat", "blobwave", "partyblob"]);
    // Clearing search returns cleanly to the continuous sectioned list.
    picker.set_query(String::new());
    assert!(!picker.is_searching());
    assert!(!picker.sections().is_empty());
    // The same packs again change nothing; toggling global updates both targets and headers.
    picker.selected = 2;
    picker.set_global_enabled("!r:example.org", "blobs_key", false);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", false))
    );
    picker.set_custom(&catalog);
    assert_eq!(picker.selected, 2);
    // Debug never leaks IDs, pack names, shortcodes, queries, or skin tone variants.
    picker.set_skin_tone(crate::emoji::SkinTone::MediumDark);
    picker.set_query("partyb".into());
    let debug = format!("{picker:?} {:?}", Modal::Emoji(picker.clone()));
    for secret in [
        "example.org",
        "blob",
        "Blobs",
        "blobs_key",
        "$m",
        "partyb",
        "MediumDark",
    ] {
        assert!(!debug.contains(secret), "{secret} leaked in {debug}");
    }
    assert!(debug.contains("skin_tone_set: true"), "{debug}");
    picker.set_custom(&EmoteCatalog::default());
    assert!(picker.custom.is_empty());
    assert!(picker.results.iter().all(|p| matches!(p, Pick::Unicode(_))));
}

#[test]
fn packs_arriving_while_the_picker_is_open_leave_the_selection_on_its_emoji() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let pack = |id: &str, name: &str, codes: &[&str]| crate::matrix::EmotePack {
        id: id.into(),
        name: name.into(),
        emojis: codes
            .iter()
            .map(|code| CustomEmoji {
                pack_name: name.into(),
                ..emoji(code)
            })
            .collect(),
        stickers: Vec::new(),
        ..crate::matrix::EmotePack::default()
    };
    let mut picker = EmojiPicker::default();
    picker.step_rows(5);
    picker.step(3);
    picker.scroll = 4;
    let before = picker.selected();
    let top_before = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    picker.set_custom(&EmoteCatalog {
        packs: vec![pack(
            "p1",
            "Blobs",
            &["blob", "blobcat", "partyblob", "blobwave"],
        )],
    });
    assert_eq!(picker.selected(), before);
    // Blobs inserts 3 rows above SMILEYS (header + 3 custom + 1 custom), so scroll
    // shifts from 4 to 7 to keep the exact same top visible emoji row.
    assert_eq!(picker.scroll, 7);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // A custom emoji stays selected as another pack comes in before it.
    // Simulate a frame having drawn (clearing the pending `reveal` from `step_rows(5)`),
    // then move selection off-screen while scrolled at row 7.
    picker.reveal = false;
    picker.selected = 1;
    let blobcat = picker.custom_at(1).unwrap().clone();
    picker.set_custom(&EmoteCatalog {
        packs: vec![
            pack("p0", "Rats", &["ratwave", "ratparty"]),
            pack("p1", "Blobs", &["blob", "blobcat", "partyblob", "blobwave"]),
        ],
    });
    assert_eq!(picker.custom_at(picker.selected), Some(&blobcat));
    // Rats inserts 2 rows (header + 2 custom) above Blobs and SMILEYS.
    assert_eq!(picker.scroll, 9);
    assert!(!picker.reveal);
    // One that is gone leaves the selection where it was.
    picker.set_custom(&EmoteCatalog {
        packs: vec![pack("p0", "Rats", &["ratwave", "ratparty", "blob"])],
    });
    assert_eq!(picker.selected, 3);
}

#[test]
fn set_custom_preserves_section_scroll_reveal_and_target_headers() {
    use crate::emoji::{EmojiCategory, RecentEntry};
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "p1".into(),
            name: "Blobs".into(),
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
            ..crate::matrix::EmotePack::default()
        }],
    };

    // 1. Selecting a recent emoji inside PEOPLE & BODY keeps selection, tab, and
    //    scroll inside PEOPLE & BODY (never jumping back to RECENT) when packs arrive.
    let mut picker = EmojiPicker::open(
        None,
        &[RecentEntry::Unicode {
            emoji: "👋".into()
        }],
        &EmoteCatalog::default(),
        crate::emoji::SkinTone::Default,
    );
    let people_sec = picker
        .sections()
        .iter()
        .position(|s| s.category == EmojiCategory::PeopleAndBody)
        .unwrap();
    let wave = emojis::get("👋").unwrap();
    let wave_in_people = picker.sections()[people_sec]
        .range
        .clone()
        .find(|&idx| picker.results[idx] == Pick::Unicode(wave))
        .expect("👋 in PEOPLE & BODY");
    picker.set_category(EmojiCategory::PeopleAndBody);
    picker.selected = wave_in_people;
    picker.reveal = true;
    let layout_before = picker.grid_layout();
    let wave_row = layout_before
        .iter()
        .position(|row| match row.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&wave_in_people),
            GridRowKind::Header(_) => false,
        })
        .unwrap();
    picker.scroll = wave_row;
    let top_before = match layout_before[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };

    picker.set_custom(&catalog);
    assert_eq!(picker.selected(), Some(Pick::Unicode(wave)));
    assert!(!picker.is_recent(picker.selected));
    assert_eq!(
        picker.section_of_result(picker.selected).unwrap().category,
        EmojiCategory::PeopleAndBody
    );
    assert_eq!(picker.category, EmojiCategory::PeopleAndBody);
    assert_eq!(picker.scroll, wave_row + 3);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // 2. After wheel-scrolling away while selection stays at index 0, arriving packs
    //    do NOT set `reveal = true` or snap back to row 0.
    let mut picker = EmojiPicker::default();
    assert_eq!(picker.selected, 0);
    picker.scroll_by(6);
    assert!(!picker.reveal);
    let old_scroll = picker.scroll;
    let top_before = match picker.grid_layout()[old_scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    picker.set_custom(&catalog);
    assert!(!picker.reveal, "wheel-scrolled view must not snap back");
    assert_eq!(picker.scroll, old_scroll + 3);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // 2b. Arrow key (setting `reveal = true` while selection is off-screen) + arriving
    //     pack in the same frame preserves `reveal == true` and syncs category from
    //     selection instead of scroll.
    let mut picker = EmojiPicker::default();
    let initial_cat = picker.category;
    picker.scroll_by(40);
    assert_ne!(picker.category, initial_cat);
    // Simulate arrow key marking reveal pending while selection stays at index 0.
    picker.reveal = true;
    picker.set_custom(&catalog);
    assert!(
        picker.reveal,
        "pending reveal from arrow key must survive arriving packs"
    );
    assert_eq!(
        picker.category, initial_cat,
        "category must sync from selection when reveal is pending"
    );

    // 3. When CUSTOM rows are inserted above SMILEYS, scroll advances by the exact
    //    height of the inserted rows so the same top emoji stays at row 0 of viewport.
    let mut picker = EmojiPicker::default();
    picker.scroll_by(3);
    let old_scroll = picker.scroll;
    let smiley_top = match picker.grid_layout()[old_scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
    };
    picker.set_custom(&catalog);
    assert_eq!(picker.scroll, old_scroll + 3);
    let new_top = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
    };
    assert_eq!(new_top, smiley_top);

    // 4. When custom emojis are identical except a legacy pack becomes a stable
    //    `m.room.image_pack`, headers refresh so `[○ all rooms]` appears; flipping
    //    only `is_enabled_globally` updates in place without refiltering.
    let mut picker = EmojiPicker::open(None, &[], &catalog, crate::emoji::SkinTone::Default);
    assert_eq!(picker.section_global_target(0), None);
    let stable = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "p1".into(),
            name: "Blobs".into(),
            room_id: Some("!r:example.org".into()),
            state_key: Some("blobs_key".into()),
            is_enabled_globally: false,
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
        }],
    };
    let count_before = picker.refilter_count();
    picker.set_custom(&stable);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", false))
    );
    assert_eq!(picker.refilter_count(), count_before + 1);

    let mut enabled = stable.clone();
    enabled.packs[0].is_enabled_globally = true;
    picker.set_custom(&enabled);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", true))
    );
    assert_eq!(picker.refilter_count(), count_before + 1);
}

#[test]
fn up_and_down_keep_their_column_across_short_and_wide_rows_and_pages_stop_at_the_ends() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "user".into(),
            name: "Blobs".into(),
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
            ..crate::matrix::EmotePack::default()
        }],
    };
    let mut picker = EmojiPicker::for_reaction(0, "$m".into());
    picker.set_custom(&catalog);
    let row_of = |picker: &EmojiPicker| picker.cell_of(picker.selected).unwrap().0;

    // From column 2 of the first custom row down through the 1-item row into Unicode.
    picker.selected = 2;
    picker.step_rows(1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    // Column x = 2 * CUSTOM_CELL = 28 -> Unicode cell at index 9 (x = 27..30).
    assert_eq!(picker.selected, 4 + 9);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);

    // From narrow cell into wide cell and back keeps column goal.
    picker.selected = 4 + 2;
    picker.goal = None;
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 4 + 2);

    // After sideways step, goal resets.
    picker.step(1);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 4 + 3);

    // Clamping at first and last item rows.
    picker.step_rows(-1_000);
    assert_eq!(picker.selected, 0);
    picker.step_rows(1_000);
    assert_eq!(row_of(&picker), picker.grid_rows() - 1);
}

#[test]
fn continuous_sections_scroll_spy_skin_tone_and_pack_subsections() {
    use crate::emoji::{EmojiCategory, RecentEntry, SkinTone};

    let recent = vec![
        RecentEntry::Unicode {
            emoji: "👍".to_owned(),
        },
        RecentEntry::Unicode {
            // Same base emoji with a different tone deduplicates under active SkinTone.
            emoji: "👍🏽".to_owned(),
        },
        RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "partyblob".to_owned(),
            url: "mxc://example.org/partyblob".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "gone".to_owned(),
            url: "mxc://example.org/gone".to_owned(),
        },
    ];
    let custom_emoji = |code: &str, pack: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: pack.into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![
            crate::matrix::EmotePack {
                id: "p1".into(),
                name: "Blobs".into(),
                room_id: Some("!r1:example.org".into()),
                state_key: Some("k1".into()),
                is_enabled_globally: true,
                emojis: vec![
                    custom_emoji("blob", "Blobs"),
                    custom_emoji("partyblob", "Blobs"),
                ],
                stickers: Vec::new(),
            },
            crate::matrix::EmotePack {
                id: "p2".into(),
                name: "Cats".into(),
                emojis: vec![custom_emoji("catjam", "Cats")],
                stickers: Vec::new(),
                ..crate::matrix::EmotePack::default()
            },
        ],
    };

    // Without custom or recent, tabs are only the 9 Unicode groups (no "All").
    let mut plain = EmojiPicker::default();
    assert_eq!(plain.categories(), &EmojiCategory::UNICODE);
    assert!(!plain.categories().contains(&EmojiCategory::Recent));
    assert!(!plain.categories().contains(&EmojiCategory::Custom));
    plain.set_category(EmojiCategory::Flags);
    plain.step_category(1);
    assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);
    plain.set_category(EmojiCategory::Custom);
    assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);

    // With recent + 2 custom packs + Medium skin tone:
    let mut picker = EmojiPicker::open(None, &recent, &catalog, SkinTone::Medium);
    assert_eq!(picker.categories()[0], EmojiCategory::Recent);
    assert_eq!(picker.categories()[1], EmojiCategory::Custom);
    // 👍 and 👍🏽 collapse into one 👍🏽 in RECENT, followed by 🚀 and :partyblob:.
    assert_eq!(picker.recent_len(), 3);
    assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏽").unwrap()));
    assert_eq!(picker.results[1], Pick::Unicode(emojis::get("🚀").unwrap()));
    assert_eq!(picker.custom_at(2).unwrap().shortcode, "partyblob");
    assert!(picker.is_recent(2));
    // Custom packs appear as separate subsections in catalog order.
    assert_eq!(picker.sections()[0].title, "RECENT");
    assert_eq!(picker.sections()[1].title, "BLOBS");
    assert!(picker.sections()[1].pack_target.is_some());
    assert_eq!(picker.sections()[2].title, "CATS");
    assert!(picker.sections()[2].pack_target.is_none());
    // Recent items still appear in their standard category sections below.
    let partyblob_count = (0..picker.results.len())
        .filter(|&i| {
            picker
                .custom_at(i)
                .is_some_and(|c| c.shortcode == "partyblob")
        })
        .count();
    assert_eq!(partyblob_count, 2);
    let thumbs_count = picker
        .results
        .iter()
        .filter(|&&p| p == Pick::Unicode(emojis::get("👍🏽").unwrap()))
        .count();
    assert_eq!(thumbs_count, 2);

    // Tab jump selects the section's first item and scrolls its header to the top;
    // clearing a search restores continuous sections.
    picker.set_query("cat".into());
    assert!(picker.is_searching());
    picker.set_category(EmojiCategory::AnimalsAndNature);
    assert!(!picker.is_searching());
    assert_eq!(picker.category, EmojiCategory::AnimalsAndNature);
    assert!(matches!(
        picker.selected(),
        Some(Pick::Unicode(e)) if e.group() == emojis::Group::AnimalsAndNature
    ));
    // Scrolling down updates active tab via scroll-spy.
    picker.scroll_by(40);
    assert_ne!(picker.category, EmojiCategory::Recent);
    // Switching skin tone live updates Unicode results everywhere.
    picker.set_skin_tone(SkinTone::Dark);
    assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏿").unwrap()));
    // If custom packs disappear, Custom tab vanishes cleanly.
    picker.set_custom(&EmoteCatalog::default());
    assert!(!picker.categories().contains(&EmojiCategory::Custom));
}

#[test]
fn moderation_modals_redact_debug_and_navigate_cleanly() {
    let mut pinned = PinnedPopup::open("!room123:example.org".into(), "Secret Room".into(), true);
    pinned.set_items(
        vec![
            crate::model::PinnedMessage {
                event_id: "$ev1:example.org".into(),
                sender: "Alice".into(),
                sender_id: Some("@alice:example.org".into()),
                day: "Today".into(),
                date: None,
                time: "12:00".into(),
                snippet: "classified launch codes".into(),
                redacted: false,
                undecryptable: false,
                ignored: false,
            },
            crate::model::PinnedMessage {
                event_id: "$ev2:example.org".into(),
                sender: "Bob".into(),
                sender_id: Some("@bob:example.org".into()),
                day: "Today".into(),
                date: None,
                time: "12:05".into(),
                snippet: "secret follow-up".into(),
                redacted: true,
                undecryptable: false,
                ignored: false,
            },
        ],
        None,
    );
    assert_eq!(pinned.selected_item().unwrap().event_id, "$ev1:example.org");
    pinned.point_at(1);
    assert_eq!(pinned.selected_item().unwrap().event_id, "$ev2:example.org");
    pinned.point_at(0);
    pinned.remove_event("$ev1:example.org");
    assert_eq!(pinned.items.len(), 1);
    assert!(pinned.selected_item().is_none());
    let (place, guard) = (&mut pinned.place, &mut pinned.guard);
    place.go(Move::Down, pinned.items.len(), Some(guard));
    assert_eq!(pinned.selected_item().unwrap().event_id, "$ev2:example.org");

    let mut redact = ReasonConfirmPopup::redact(
        "!room123:example.org".into(),
        crate::model::ItemRef::Event("$ev1:example.org".into()),
        "Alice".into(),
        "classified launch codes".into(),
        false,
    );
    redact.reason.set("top secret reason");
    assert!(redact.on_reason());
    redact.step(1);
    assert!(redact.on_submit());
    redact.flip_button();
    assert!(redact.on_cancel());
    redact.focus_reason();
    assert!(redact.on_reason());

    let mut ban = ReasonConfirmPopup::ban(
        "!room123:example.org".into(),
        "@bob:example.org".into(),
        "Bob".into(),
    );
    ban.reason.set("private ban reason");
    let kick = ReasonConfirmPopup::kick(
        "!room123:example.org".into(),
        "@bob:example.org".into(),
        "Bob".into(),
    )
    .with_reason("private kick reason");
    let unban = ReasonConfirmPopup::unban(
        "!room123:example.org".into(),
        "@bob:example.org".into(),
        "Bob".into(),
    );

    let debug = format!(
        "{pinned:?} {:?} {redact:?} {ban:?} {kick:?} {unban:?}",
        pinned.items[0]
    );
    for secret in [
        "Secret",
        "$ev1",
        "$ev2",
        "Alice",
        "alice",
        "Bob",
        "bob",
        "classified",
        "launch",
        "follow-up",
        "top secret",
        "private ban",
        "private kick",
    ] {
        assert!(!debug.contains(secret), "{secret} leaked in {debug}");
    }
}

#[test]
fn emoji_picker_open_populates_once_for_compose_and_reaction() {
    use crate::emoji::RecentEntry;
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};

    let catalog = EmoteCatalog {
        packs: vec![EmotePack {
            id: "p".into(),
            name: "Pack".into(),
            emojis: vec![CustomEmoji {
                shortcode: "blobcat".into(),
                url: "mxc://example.org/blobcat".into(),
                body: None,
                pack_name: "Pack".into(),
            }],
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    let recent = vec![
        RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "blobcat".to_owned(),
            url: "mxc://example.org/blobcat".to_owned(),
        },
    ];

    let react = EmojiPicker::open(
        Some((0, "$ev".into())),
        &recent,
        &catalog,
        crate::emoji::SkinTone::Default,
    );
    assert_eq!(react.refilter_count(), 1);
    assert_eq!(react.recent_len(), 2);
    assert_eq!(react.custom.len(), 1);
    assert_eq!(react.selected, 0);

    let compose = EmojiPicker::open(None, &recent, &catalog, crate::emoji::SkinTone::Default);
    assert_eq!(compose.refilter_count(), 1);
    assert_eq!(compose.recent_len(), 2);
    assert_eq!(compose.custom.len(), 1);
    assert_eq!(compose.selected, 0);
    assert_eq!(
        compose.results[0],
        Pick::Unicode(emojis::get("🚀").unwrap())
    );
    assert_eq!(compose.results[1], Pick::Custom(0));
}

#[test]
fn quick_react_popup_steps_wraps_and_redacts_debug() {
    let mut qr = QuickReactPopup::new(
        crate::menu::MessageRef {
            room_id: "!secret-room:example.org".into(),
            thread: None,
            id: "$secret-msg:example.org".into(),
            index: 0,
            state: crate::model::SendState::Sent,
            kind: crate::model::MsgKind::Text,
            on_server: true,
            pinned: false,
        },
        crate::emoji::resolve_quick_reactions(None, crate::emoji::SkinTone::Default),
        crate::menu::Anchor::at(4, 4),
    );
    assert_eq!(qr.more_index(), 7);
    assert_eq!(qr.selected_emoji().map(Emoji::as_str), Some("👍"));
    qr.step(-1);
    assert_eq!(qr.selected, 7);
    assert!(qr.selected_emoji().is_none());
    qr.step(1);
    assert_eq!(qr.selected, 0);
    let dbg = format!("{qr:?}");
    for secret in ["!secret-room", "$secret-msg", "👍", "❤️"] {
        assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
    }
}
