//! Every kind of popup, and the app without one, in windows of every size up to 30 by 12 and a few
//! others: nothing panics, however little room there is.

use super::*;

/// The context menu of one of our own messages, with Delete selected, which asks first, or
/// not, and a title, hanging from the far corner.
fn menu_modal(delete: bool) -> Option<crate::modal::Modal> {
    use crate::menu::{Anchor, Menu, MessageFacts, Target, message_items};
    let message = crate::model::Message {
        body: "hello".into(),
        own: true,
        ..Default::default()
    };
    let keys = crate::keymap::Keymap::default();
    let items = message_items(&message, MessageFacts::default(), &keys);
    let target = Target::Composer {
        room_id: "rust".into(),
    };
    let mut menu = Menu::new(target, "A title", items, Anchor::at(u16::MAX, u16::MAX))?;
    if delete {
        menu.selected = menu.items.iter().position(|item| item.label == "Delete")?;
    }
    Some(crate::modal::Modal::Menu(menu))
}

/// The popups `tiny_sizes_do_not_panic` draws: some in states of their own, then one
/// of every kind (`modal::tests::every_popup`).
fn tiny_size_modals() -> Vec<Option<crate::modal::Modal>> {
    use crate::modal::{EmojiPicker, LoginForm, Modal, RecoveryForm, SettingsMenu};
    let mut with_palette = App::demo();
    with_palette.perform(Action::OpenPalette);
    let palette_modal = with_palette.modal.take();
    let mut with_global_search = App::demo();
    with_global_search.perform(Action::SearchEverywhere);
    let global_search_modal = with_global_search.modal.take();
    use crate::manage::{InfoPopup, NewPopup, Stage};
    let mut create = NewPopup::new(Stage::Create);
    create.error = Some("an error".into());
    let mut with_info = App::demo();
    with_info.perform(Action::RoomInfo);
    let Some(Modal::RoomInfo(mut info)) = with_info.modal.take() else {
        panic!("room info did not open");
    };
    info.on_top = crate::manage::OnTop::Field(crate::manage::InfoRow::Topic, "a topic".into());
    let _: &InfoPopup = &info;
    let with_keybinds = Some(Modal::Keybinds(crate::keymap::Editor::new(
        &crate::keymap::Keymap::default(),
    )));
    let modals = [
        None,
        Some(Modal::Emoji(EmojiPicker::default())),
        Some(Modal::Settings(SettingsMenu::default())),
        Some(Modal::Login(LoginForm::new(Some("an error".into())))),
        Some(Modal::Login(LoginForm::reauth(
            crate::matrix::ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:example.org".into(),
                device_id: "DEV1".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            "Session expired.".into(),
        ))),
        Some(Modal::Login(LoginForm::reauth(
            crate::matrix::ReauthTarget {
                homeserver: "https://sso.example.org".into(),
                user_id: "@alice:sso.example.org".into(),
                device_id: "DEV2".into(),
                kind: crate::matrix::ReauthKind::Browser,
                client_id: Some("cid".into()),
            },
            "Session expired.".into(),
        ))),
        Some(Modal::Recovery(RecoveryForm::default())),
        palette_modal,
        global_search_modal,
        with_keybinds,
        Some(Modal::New(Box::new(NewPopup::new(Stage::Choose)))),
        Some(Modal::New(Box::new(NewPopup::new(Stage::Browse)))),
        Some(Modal::New(Box::new(create))),
        Some(Modal::RoomInfo(info)),
        menu_modal(false),
        menu_modal(true),
        {
            let mut pinned =
                crate::modal::PinnedPopup::open("!r:example.org".into(), "rust".into(), true);
            pinned.set_items(
                vec![crate::model::PinnedMessage {
                    event_id: "$p1:example.org".into(),
                    sender: "carol".into(),
                    sender_id: Some("@carol:example.org".into()),
                    day: "Today".into(),
                    date: None,
                    time: "09:12".into(),
                    snippet: "Pinned message snippet".into(),
                    redacted: false,
                    undecryptable: false,
                    ignored: false,
                }],
                None,
            );
            Some(Modal::Pinned(pinned))
        },
        Some(Modal::Threads(crate::modal::ThreadsPopup::new(
            "rust".into(),
            "rust".into(),
            1,
            vec![crate::model::ThreadInfo {
                root: "demo:0".into(),
                sender: "alice".into(),
                text: "A thread".into(),
                replies: 2,
                latest_sender: Some("bob".into()),
                latest_when: Some("10:32".into()),
                unread: true,
                mine: false,
            }],
            crate::modal::ThreadsLoad::Done,
        ))),
        Some(Modal::ReasonConfirm(
            crate::modal::ReasonConfirmPopup::redact(
                "!r:example.org".into(),
                crate::model::ItemRef::Event("$p1:example.org".into()),
                "carol".into(),
                "Off-topic preview text".into(),
                false,
            ),
        )),
        Some(Modal::ReasonConfirm(crate::modal::ReasonConfirmPopup::ban(
            "!r:example.org".into(),
            "@bob:example.org".into(),
            "bob".into(),
        ))),
        Some(Modal::CrashNote(crate::modal::CrashNotePopup::new(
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
        ))),
    ];
    let every_kind = crate::modal::tests::every_popup().into_iter().map(Some);
    modals.into_iter().chain(every_kind).collect()
}

/// The popups of [`tiny_size_modals`] over the demo, each `false`; and, `true`, the
/// popups whose rows come from the app, over an app that has some (see [`populate`]).
fn tiny_size_scenes() -> Vec<(Option<crate::modal::Modal>, bool)> {
    use crate::modal::Modal;
    tiny_size_modals()
        .into_iter()
        .map(|modal| (modal, false))
        .chain(
            [
                Modal::Identities(crate::identity::IdentitiesPopup::default()),
                Modal::Saved(crate::saved::SavedPopup::list()),
                Modal::Verify(crate::verify::VerifyPopup::flow()),
            ]
            .map(|modal| (Some(modal), true)),
        )
        .collect()
}

/// Gives the demo what some popups list: people whose identity changed, saved
/// messages, and a verification at the comparing of its emoji.
fn populate(app: &mut App) {
    use crate::identity::{ChangedPerson, Warning};
    use crate::matrix::{SasEmoji, VerifyStage, VerifyUpdate};
    let open = app.open_index().expect("a room is open");
    let watch = app.identities.watch(app.rooms[open].id.clone());
    let people = [
        ("@bob:example.org", "Bob", Warning::Changed),
        (
            "@carol:example.org",
            "Carol with a name too long for any row",
            Warning::Changed,
        ),
        ("@dave:example.org", "Dave", Warning::VerifiedChanged),
    ]
    .map(|(id, name, warning)| ChangedPerson::new(id.into(), Some(name), false, warning));
    app.identities.listed(watch, people.into(), 5);
    for index in 0..app.rooms[open].messages.len().min(4) {
        app.timeline.selected = Some(index);
        app.perform(Action::SaveForLater);
    }
    app.timeline.selected = None;
    assert!(app.bookmarks.store.len() > 1 && app.identities.people.len() == 3);
    let emoji = ["🐶", "🔑", "🎸", "☂️", "🚀", "🌵", "📕"].map(|symbol| SasEmoji {
        symbol: symbol.into(),
        name: "Umbrella with a long name".into(),
    });
    app.verify.flow = Some(VerifyUpdate {
        flow: 1,
        peer: "a phone with a long device name".into(),
        own: true,
        one_device: false,
        this_device: true,
        peer_verified: false,
        stage: VerifyStage::Compare {
            emoji: emoji.into(),
            decimals: (1234, 5678, 9012),
        },
    });
}

#[test]
fn tiny_sizes_do_not_panic() {
    // Every size up to 30 by 12 (a layout subtraction that goes below zero shows at
    // one of them), then a few wide or flat ones.
    let sizes: Vec<(u16, u16)> = (0..=30)
        .flat_map(|w| (0..=12).map(move |h| (w, h)))
        .chain([(61, 5), (200, 2), (80, 24)])
        .collect();
    // Drawn only: the test backend cannot print a screen without columns.
    let draw = |app: &mut App, width: u16, height: u16| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
    };
    // Some 20,000 screens: the popups are shared out to a few threads, each making
    // its own (a panic in one fails the test when the scope ends).
    let threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .min(8);
    let crash_note_fixture = crate::crash::format_note(
        crate::platform::Platform::Terminal,
        crate::crash::CrashPart::Ui,
        Some("717c556 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/ui/timeline.rs"),
        Some(412),
        Some(1_797_430_925),
    );
    std::thread::scope(|scope| {
        for first in 0..threads {
            let sizes = &sizes;
            let crash_note_fixture = &crash_note_fixture;
            scope.spawn(move || {
                let scenes = tiny_size_scenes().into_iter().skip(first).step_by(threads);
                for (modal, populated) in scenes {
                    let mut app = App::demo();
                    if modal.is_none() {
                        app.set_crash_note(Some(crash_note_fixture.clone()));
                    }
                    app.perform(Action::ToggleHelp);
                    if populated {
                        populate(&mut app);
                    }
                    app.modal = modal;
                    for &(w, h) in sizes {
                        // (Anew at every size: where there is no room for it, it is over.)
                        if let Some(crate::modal::Modal::Menu(menu)) = &app.modal
                            && let Some(run) = menu.asks_first(menu.selected)
                        {
                            app.set_window_asks(Some(About::Entry(run)));
                        }
                        draw(&mut app, w, h);
                        if app.modal.is_none() {
                            app.perform(Action::FocusNext);
                        }
                    }
                }
            });
        }
    });
    // Also exercise the completion popup across all tiny sizes.
    let mut completed = App::demo();
    for c in "@".chars() {
        completed.on_event(key(KeyCode::Char(c)));
    }
    for &(w, h) in &sizes {
        draw(&mut completed, w, h);
    }
    // Also exercise the stepping picture viewer (timeline and gallery) across all tiny sizes.
    let mut tv_app = App::demo();
    tv_app.images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
    let mut room = crate::model::Room::new("!tiny", "Tiny", crate::model::RoomKind::Room);
    for id in ["p1", "p2"] {
        room.messages.push(crate::model::Message {
            id: id.into(),
            item: Some(crate::model::ItemRef::Event(format!("${id}"))),
            sender: "alice".into(),
            body: format!("🖼  {id}.png"),
            image: Some(crate::images::testing::remote_image(
                &format!("mxc://example.org/{id}"),
                Some((640, 480)),
            )),
            ..crate::model::Message::default()
        });
    }
    tv_app.rooms = vec![room];
    tv_app.active = 0;
    tv_app.timeline.selected = Some(1);
    tv_app.perform(Action::Open);
    assert!(tv_app.viewer_nav().is_some());
    for &(w, h) in &sizes {
        draw(&mut tv_app, w, h);
    }
    // Gallery viewer with video Play button + arrows across all tiny sizes.
    tv_app.on_event(key(KeyCode::Esc));
    tv_app.perform(Action::OpenGallery);
    tv_app.on_event(key(KeyCode::Enter));
    assert!(tv_app.viewer_nav().is_some_and(|n| n.from_gallery));
    for &(w, h) in &sizes {
        draw(&mut tv_app, w, h);
    }
}
