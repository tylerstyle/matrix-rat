use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::text_field::tests::cases::{login, secret};
use crate::app::text_field::tests::{demo, edit, shell};
use crate::devices::{KeysPopup, KeysStage, SessionStage, SessionsPopup};
use crate::grant::{Grant, Step};
use crate::input::ShellCommand;
use crate::lineedit::LineEdit;
use crate::manage::{InfoPopup, NewPopup, OnTop, RoleChooser, SettingSubview, Stage as NewStage};
use crate::modal::{
    Modal, PinnedPopup, PollVotePopup, ReasonConfirmPopup, ReportForm, SettingsMenu,
};
use crate::model::{Message, PollAnswer, PollInfo, RoomKind};
use crate::person::{Own, Person};
use crate::saved::SavedPopup;
use crate::verify::VerifyPopup;

/// The popups and states without a text field in focus, and the help and the
/// picture viewer: no target, and an edit or Submit there does nothing.
#[test]
fn no_target_behind_popups_without_a_field_nor_the_help_and_the_viewer() {
    let menu = || {
        crate::menu::Menu::new(
            crate::menu::Target::Room {
                id: "!room:example.org".into(),
                kind: RoomKind::Room,
            },
            "Room",
            vec![crate::menu::Item {
                label: "Mark as read".into(),
                hint: String::new(),
                run: None,
                confirm: None,
            }],
            crate::menu::Anchor::at(0, 0),
        )
        .unwrap()
    };
    let poll = PollInfo {
        question: "Lunch?".into(),
        max_selections: 1,
        answers: vec![PollAnswer {
            id: "a".into(),
            text: "Pizza".into(),
            votes: 0,
            own: false,
        }],
        ..PollInfo::default()
    };
    let message = Message {
        id: "m".into(),
        body: "hello".into(),
        ..Message::default()
    };
    let mut role_chooser = InfoPopup::new("!room:example.org", "Room", RoomKind::Room);
    role_chooser.on_top = OnTop::Roles(RoleChooser::new(
        &Person::from_member(&crate::matrix::RoomMember::default(), true),
        Own {
            creator: true,
            level: 100,
            admins: 1,
        },
    ));
    let mut addresses = InfoPopup::new("!room:example.org", "Room", RoomKind::Room);
    addresses.on_top = OnTop::Page(SettingSubview::Addresses {
        input: LineEdit::new(),
        focus: 0,
        selected: 0,
        error: None,
        notice: None,
    });
    let mut busy = login(0);
    busy.busy = Some("Logging in…".into());
    let mut report = ReportForm::new(
        "!room:example.org".into(),
        "$event:example.org".into(),
        None,
        "Bob".into(),
        false,
    );
    report.focus = ReportForm::REASON + 1;
    let mut confirm = ReasonConfirmPopup::ban(
        "!room:example.org".into(),
        "@bob:example.org".into(),
        "Bob".into(),
    );
    confirm.focus = 1;
    let mut verify_typing = VerifyPopup::set_up();
    verify_typing.password = Some(secret("pw"));
    let popups = [
        ("menu", Modal::Menu(menu())),
        (
            "keybinds",
            Modal::Keybinds(crate::keymap::Editor::new(&crate::keymap::Keymap::default())),
        ),
        (
            "poll vote",
            Modal::PollVote(PollVotePopup::from_poll(
                "!room:example.org".into(),
                "$poll:example.org".into(),
                &poll,
            )),
        ),
        (
            "pinned",
            Modal::Pinned(PinnedPopup::open(
                "!room:example.org".into(),
                "Room".into(),
                true,
            )),
        ),
        (
            "details",
            Modal::Details(Box::new(crate::details::DetailsPopup::new(
                &message, true, true, 1,
            ))),
        ),
        (
            "verify without a field",
            Modal::Verify(VerifyPopup::status()),
        ),
        // The field is there but has not the focus (a button has).
        ("verify on a button", Modal::Verify(verify_typing)),
        ("settings", Modal::Settings(SettingsMenu::default())),
        ("busy login", Modal::Login(busy)),
        ("report on a button", Modal::Report(report)),
        ("confirm on a button", Modal::ReasonConfirm(confirm)),
        ("role chooser", Modal::RoomInfo(Box::new(role_chooser))),
        (
            "addresses not editable",
            Modal::RoomInfo(Box::new(addresses)),
        ),
        ("saved list", Modal::Saved(SavedPopup::list())),
        ("sessions list", Modal::Sessions(Box::default())),
        (
            "a device being added",
            Modal::Sessions(Box::new(SessionsPopup {
                stage: SessionStage::Grant(Box::new(Grant::new(Some(1), Step::Keys))),
                ..SessionsPopup::default()
            })),
        ),
        (
            "key status",
            Modal::Keys(Box::new(KeysPopup {
                stage: KeysStage::Status,
                focus: None,
            })),
        ),
        (
            "new: choose",
            Modal::New(Box::new(NewPopup::new(NewStage::Choose))),
        ),
    ];
    let nothing = |app: &mut App, what: &str| {
        assert_eq!(app.text_focus(), None, "{what}");
        let before = format!("{:?}", app.modal);
        app.dirty = false;
        edit(app, "typed", 5);
        assert!(!app.dirty, "{what}");
        assert!(app.composer.is_empty(), "{what}");
        shell(app, ShellCommand::Submit);
        assert_eq!(format!("{:?}", app.modal), before, "{what}");
    };
    for (what, popup) in popups {
        let (mut app, _commands) = demo();
        app.modal = Some(popup);
        nothing(&mut app, what);
    }
    // Those opened the way the user opens them.
    let (mut app, _commands) = demo();
    app.perform(Action::Doctor);
    assert!(matches!(app.modal, Some(Modal::Doctor(_))));
    nothing(&mut app, "doctor");
    let (mut app, _commands) = demo();
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(Action::ArchiveRoom);
    assert!(matches!(app.modal, Some(Modal::Collect(_))));
    nothing(&mut app, "collect");
    // The help and the viewer cover the composer.
    let (mut app, _commands) = demo();
    app.help_open = true;
    nothing(&mut app, "help");
    let (mut app, _commands) = demo();
    app.images.open_viewer(&crate::model::ImageInfo {
        key: crate::model::DEMO_IMAGE.to_owned(),
        source: crate::model::ImageSource::Demo,
        name: "photo.png".to_owned(),
        caption: None,
        dimensions: Some((10, 10)),
        size: Some(10),
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    nothing(&mut app, "viewer");
}
