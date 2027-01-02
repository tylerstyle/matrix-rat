use super::*;
use crate::lineedit::LineEdit;
use crate::lists::Move;
use crate::matrix::{EmoteCatalog, ReauthKind, ReauthTarget, StickerItem};

/// Every kind of popup, each holding recognisable private things (typed text, ids,
/// names, paths, messages): none of them shows in `Debug`.
/// Strings the popups of [`every_popup`] hold that no `Debug` output may show.
const PRIVATE: &[&str] = &[
    "secret", "Secret", "alice", "Alice", "hunter2", "DEVHUSH", "/home/", "mxc:", "🐙",
];

/// One popup of every kind, each holding what it would hold in use (names, ids,
/// typed text, paths: see [`PRIVATE`]); for the privacy test and the test that
/// draws every popup at every small size (`ui::tests::small_sizes`).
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
        crate::modal::ThreadsLoad::Done,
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
            ids_of: 0,
            item: Some(crate::model::ItemRef::Event(
                "$secret-event:example.org".into(),
            )),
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
    popups.into()
}

/// Names every kind of popup with one of its stored screens: a new one does not compile here until
/// it has a line.
macro_rules! kinds {
    ($($kind:ident: $screen:literal,)*) => {
        pub(crate) const KINDS: &[&str] = &[$(stringify!($kind)),*];
        /// The names of their `.snap` files begin with the module of the test.
        pub(crate) const SCREENS: &[&str] = &[$($screen),*];

        fn kind(modal: &Modal) -> &'static str {
            match modal {
                $(Modal::$kind(_) => stringify!($kind),)*
            }
        }
    };
}

kinds! {
    Login: "login_form",
    Recovery: "browser_recovery_wide",
    Emoji: "emoji_picker_react_80x24",
    QuickReact: "window_quick_reactions",
    Settings: "settings_menu",
    Verify: "verify_compare",
    Search: "find_bar",
    Palette: "command_palette",
    GlobalSearch: "global_search",
    New: "new_chooser",
    RoomInfo: "room_info",
    UserInfo: "user_info_modal",
    OwnProfile: "own_profile_modal",
    Menu: "menu_message",
    Keybinds: "keybinds_editor",
    IgnoredUsers: "ignored_users_popup",
    Report: "report_form_modal",
    Pinned: "pinned_popup",
    ReasonConfirm: "reason_confirm_redact",
    Sessions: "sessions_popup",
    Keys: "keys_popup_ok",
    PollForm: "window_poll_form",
    PollVote: "window_poll_vote",
    Stickers: "window_stickers",
    Details: "message_details",
    Threads: "threads_popup",
    Keywords: "keywords_popup",
    Identities: "the_list_of_changed_identities_80x24",
    Doctor: "doctor_80x24",
    Saved: "saved_gone_80",
    Collect: "phone_archive_dialog_41",
    Gallery: "gallery_list_80",
    Toast: "toast_popup_41_browser",
    CrashNote: "window_crash_note",
}

#[test]
fn every_popup_has_one_of_every_kind() {
    let there: Vec<&str> = every_popup().iter().map(kind).collect();
    let mut left = KINDS.iter().filter(|kind| !there.contains(kind));
    if let Some(kind) = left.next() {
        panic!(
            "add a `Modal::{kind}` with private words in it to `every_popup` in \
             engine/src/modal/tests.rs: other tests look whether they get into a log, and whether \
             the window can be drawn in every size"
        );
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
    assert_eq!(redact.focus, ReasonConfirmPopup::CONFIRM);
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
