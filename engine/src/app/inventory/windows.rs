//! The table of the app's windows ([`fixtures`]): each kind, and what it asks or shows on the way
//! (a window that waits for an answer, a question before something is done, a page of its own). A
//! new window gets an entry at its subject; the tests say so if it has none.
//!
//! An entry only sets the window up. Its two marks say what is true of it: whether `Esc` stands in
//! its footer (`has_esc_footer`), and whether a tap beside it leaves it open (`backdrop_ignored`).

use std::path::Path;

use super::Fixture;
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::global_search::GlobalSearch;
use crate::app::question::About;
use crate::details::DetailsPopup;
use crate::devices::{
    ExportForm, ImportForm, KeysPopup, KeysStage, Rename, SessionStage, SessionsPopup, SignOut,
};
use crate::grant::{Grant, Modules, Refusal, Step};
use crate::input::{KeyCode, KeyModifiers};
use crate::keymap::{Editor, EditorStage, Keymap};
use crate::keywords::KeywordsPopup;
use crate::lineedit::LineEdit;
use crate::manage::{
    BanPrompt, Confirm, InfoPopup, InfoRow, NewPopup, OnTop, RoleChooser, SettingSubview,
    Stage as NewStage,
};
use crate::matrix::{
    EmoteCatalog, EmotePack, GrantEnd, MatrixHandle, RoomMember, StickerItem, VerifyStage,
    VerifyUpdate,
};
use crate::modal::{
    EmojiPicker, IgnoredUsersPopup, LoginForm, Modal, PinnedPopup, PollFormPopup, PollVotePopup,
    ReasonConfirmPopup, RecoveryForm, ReportForm, SettingsMenu, StickerPicker, ThreadsPopup,
};
use crate::model::{
    DEMO_IMAGE, ImageInfo, ImageSource, Message, PollAnswer, PollInfo, RoomKind, ThreadInfo,
};
use crate::palette::{Category, ForwardTarget, Palette, Pick as RoomPick, PickItem};
use crate::people::{OwnProfilePopup, UserInfoPopup};
use crate::person::{Own, Person};
use crate::saved::{RemindForm, SavedPopup};
use crate::verify::VerifyPopup;

/// Two people of the open room whose identity changed, one of them verified before.
pub(in crate::app) fn changed_people() -> Vec<crate::identity::ChangedPerson> {
    use crate::identity::{ChangedPerson, Warning};
    vec![
        ChangedPerson::new(
            "@carol:example.org".into(),
            Some("Carol"),
            false,
            Warning::VerifiedChanged,
        ),
        ChangedPerson::new(
            "@bob:example.org".into(),
            Some("Bob"),
            false,
            Warning::Changed,
        ),
    ]
}

/// A recovery key on its page, made up for the tests.
fn test_shown_key() -> crate::recovery::ShownKey {
    crate::recovery::ShownKey::new(
        crate::matrix::RecoveryKey::new(
            "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC".to_owned(),
        ),
        false,
        false,
    )
}

fn user_info_base() -> UserInfoPopup {
    UserInfoPopup::new(
        "@bob:example.org".into(),
        Some("!room:example.org".into()),
        Some("Bob".into()),
        None,
        false,
        0,
        1,
        1,
        true,
    )
}

pub(super) fn room_info_base() -> InfoPopup {
    InfoPopup::new("!room:example.org", "Room", RoomKind::Room)
}

/// The sessions popup while a device is added with a QR code, at `step`.
fn add_device(app: &mut App, step: Step) {
    app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
        stage: SessionStage::Grant(Box::new(Grant::new(Some(1), step))),
        ..SessionsPopup::default()
    })));
}

/// The login screen while a login by a QR code is at `step`.
fn by_code(app: &mut App, step: crate::qr_login::Step) {
    let mut login = crate::qr_login::QrLogin::new(1);
    login.go(step);
    let mut form = LoginForm::new(None);
    form.show_code(login);
    app.modal = Some(Modal::Login(form));
}

pub(in crate::app) fn fixtures() -> Vec<Fixture> {
    vec![
        // Login: idle (no Esc footer; Esc and backdrop do nothing) and busy (Esc cancels,
        // footer Esc cancels, backdrop does nothing).
        Fixture {
            name: "login idle",
            setup: |app| app.modal = Some(Modal::Login(LoginForm::new(None))),
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login busy",
            setup: |app| {
                let mut form = LoginForm::new(None);
                form.busy = Some("Logging in…".into());
                app.modal = Some(Modal::Login(form));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // A login by a QR code: Esc stops it (or asks first), or goes back from its end.
        Fixture {
            name: "login code",
            setup: |app| {
                let code = crate::grant::Modules::new(&[7; 118]).unwrap();
                by_code(app, crate::qr_login::Step::Code(code));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code digits",
            setup: |app| {
                by_code(
                    app,
                    crate::qr_login::Step::Digits(crate::grant::Digits::new()),
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code approve",
            setup: |app| {
                let user_code = Some("ABCD-EFGH".into());
                by_code(app, crate::qr_login::Step::Approve { user_code });
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code keys",
            setup: |app| by_code(app, crate::qr_login::Step::Keys { asked: None }),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code keys asked",
            setup: |app| {
                let asked = Some(crate::qr_login::KeysFocus::GoOn);
                by_code(app, crate::qr_login::Step::Keys { asked });
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "login code ended",
            setup: |app| {
                by_code(
                    app,
                    crate::qr_login::Step::Ended {
                        end: crate::matrix::QrLoginEnd::WrongDigits,
                        left: crate::matrix::Left::Nothing,
                    },
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Recovery: idle and busy (Esc & footer close, backdrop does nothing).
        Fixture {
            name: "recovery idle",
            setup: |app| app.modal = Some(Modal::Recovery(RecoveryForm::default())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "recovery busy",
            setup: |app| {
                app.modal = Some(Modal::Recovery(RecoveryForm {
                    busy: true,
                    ..RecoveryForm::default()
                }));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Verify: status, running set-up (no buttons, only footer Esc), and compare flow
        // (backdrop does nothing on all).
        Fixture {
            name: "verify status",
            setup: |app| app.modal = Some(Modal::Verify(VerifyPopup::status())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "verify set-up running",
            setup: |app| {
                app.verify.setting_up = true;
                app.modal = Some(Modal::Verify(VerifyPopup::set_up()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "verify compare flow",
            setup: |app| {
                app.verify.flow = Some(VerifyUpdate {
                    flow: 1,
                    peer: "phone".into(),
                    own: true,
                    one_device: false,
                    this_device: true,
                    peer_verified: false,
                    stage: VerifyStage::Compare {
                        emoji: Vec::new(),
                        decimals: (1, 2, 3),
                    },
                });
                app.modal = Some(Modal::Verify(VerifyPopup::flow()));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Settings: browsing (closes) and editing a text value (steps back to browse).
        Fixture {
            name: "settings browse",
            setup: |app| app.modal = Some(Modal::Settings(SettingsMenu::default())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "settings editing",
            setup: |app| {
                app.modal = Some(Modal::Settings(SettingsMenu {
                    editing: Some(LineEdit::from("~/Downloads")),
                    ..SettingsMenu::default()
                }));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Keybinds: browse (closes), capture (steps back), conflict (steps back).
        Fixture {
            name: "keybinds browse",
            setup: |app| {
                app.modal = Some(Modal::Keybinds(Editor::new_on(
                    &Keymap::default(),
                    app.platform,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keybinds capture",
            setup: |app| {
                let mut ed = Editor::new_on(&Keymap::default(), app.platform);
                ed.stage = EditorStage::Capture;
                app.modal = Some(Modal::Keybinds(ed));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keybinds conflict",
            setup: |app| {
                let mut ed = Editor::new_on(&Keymap::default(), app.platform);
                ed.stage = EditorStage::Conflict {
                    code: KeyCode::Char('x'),
                    mods: KeyModifiers::CONTROL,
                    displaced: Action::ToggleSidebar,
                };
                app.modal = Some(Modal::Keybinds(ed));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // New: Choose (closes), non-single sub-stage (steps back to Choose), Preview from
        // Browse (steps back to Browse).
        Fixture {
            name: "new choose",
            setup: |app| app.modal = Some(Modal::New(Box::new(NewPopup::new(NewStage::Choose)))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "new sub-stage back to choose",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Choose);
                popup.go(NewStage::Direct);
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "new preview from browse",
            setup: |app| {
                let mut popup = NewPopup::new(NewStage::Browse);
                popup.go(NewStage::Preview);
                popup.preview_from_browse = true;
                app.modal = Some(Modal::New(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // RoomInfo: main (closes), editing row, ban prompt, role chooser, setting view.
        Fixture {
            name: "room info main",
            setup: |app| app.modal = Some(Modal::RoomInfo(Box::new(room_info_base()))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info editing",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("hi"));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info ban prompt",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top =
                    OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info role chooser",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top = OnTop::Roles(RoleChooser::new(
                    &Person::from_member(&RoomMember::default(), true),
                    Own {
                        creator: true,
                        level: 100,
                        admins: 1,
                    },
                ));
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info setting view",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                    confirm: LineEdit::new(),
                    focus: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info spaces of a join rule",
            setup: |app| {
                let mut info = room_info_base();
                info.on_top = OnTop::Page(SettingSubview::JoinSpaces {
                    rule: crate::matrix::RoomJoinRule::Restricted,
                    rows: Vec::new(),
                    selected: 0,
                    focus: 0,
                    error: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info listing question",
            setup: |app| {
                // (Nothing leads there before the details have come.)
                let mut info = super::filled_windows::populated_room_info();
                info.on_top = OnTop::Page(SettingSubview::ListConfirm {
                    focus: 2,
                    scroll: 0,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info confirm",
            setup: |app| {
                app.modal = Some(Modal::RoomInfo(Box::new(room_info_base())));
                app.set_window_asks(Some(About::Row(Confirm::Leave)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info filter",
            setup: |app| {
                let mut info = room_info_base();
                info.filter = LineEdit::from("bob");
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "room info addresses confirm delete",
            setup: |app| {
                let mut info = room_info_base();
                let mut details = crate::matrix::RoomDetails {
                    local_aliases: vec!["#old:example.org".into()],
                    ..crate::matrix::RoomDetails::default()
                };
                details.settings_power.can_aliases = true;
                info.set_details(details);
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::new(),
                    focus: 0,
                    selected: 0,
                    error: None,
                    notice: None,
                });
                app.modal = Some(Modal::RoomInfo(Box::new(info)));
                app.set_window_asks(Some(About::Address("#old:example.org".into())));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // UserInfo: idle (closes), ban/role/confirm sub-states (step back), busy (Esc &
        // footer close; backdrop does nothing).
        Fixture {
            name: "user info idle",
            setup: |app| app.modal = Some(Modal::UserInfo(Box::new(user_info_base()))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info ban prompt",
            setup: |app| {
                let mut popup = user_info_base();
                popup.on_top =
                    OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info role chooser",
            setup: |app| {
                let mut popup = user_info_base();
                popup.on_top = OnTop::Roles(RoleChooser::new(
                    &Person::from_member(&RoomMember::default(), true),
                    Own {
                        creator: true,
                        level: 100,
                        admins: 1,
                    },
                ));
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info confirm",
            setup: |app| {
                app.modal = Some(Modal::UserInfo(Box::new(user_info_base())));
                let question = Confirm::Ignore("@bob:example.org".into());
                app.set_window_asks(Some(About::Row(question)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "user info busy",
            setup: |app| {
                let mut popup = user_info_base();
                popup.busy = Some("Working…");
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // OwnProfile: idle (closes) and busy (Esc, footer tap, and backdrop all wait —
        // leaving the state unchanged, asserted explicitly in `closing.rs`).
        Fixture {
            name: "own profile idle",
            setup: |app| {
                app.modal = Some(Modal::OwnProfile(OwnProfilePopup::new(
                    Some("@me:example.org".into()),
                    None,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "own profile busy",
            setup: |app| {
                let mut form = OwnProfilePopup::new(Some("@me:example.org".into()), None);
                form.busy = Some("Saving…");
                app.modal = Some(Modal::OwnProfile(form));
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        // Details: Facts view (closes) and Source view (flips back to Facts).
        Fixture {
            name: "details facts",
            setup: |app| {
                let msg = Message {
                    id: "m".into(),
                    body: "hello".into(),
                    ..Message::default()
                };
                app.modal = Some(Modal::Details(Box::new(DetailsPopup::new(
                    &msg, true, true, 1,
                ))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "details source",
            setup: |app| {
                let msg = Message {
                    id: "m".into(),
                    body: "hello".into(),
                    ..Message::default()
                };
                let mut details = DetailsPopup::new(&msg, true, true, 1);
                details.flip();
                app.modal = Some(Modal::Details(Box::new(details)));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Remaining Modal variants.
        Fixture {
            name: "emoji picker",
            setup: |app| {
                app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
                    0,
                    "$event:example.org".into(),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "palette",
            setup: |app| app.perform(Action::OpenPalette),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "palette picker",
            setup: |app| {
                let items = vec![PickItem {
                    id: "!r:example.org".into(),
                    name: "Room".into(),
                    hint: None,
                    category: Category::Room,
                }];
                let target = ForwardTarget {
                    from_room_id: "!here:example.org".into(),
                    event_id: "$e".into(),
                    preview: "hi".into(),
                };
                app.modal = Some(Modal::Palette(Palette::open_pick(
                    &items,
                    RoomPick::Forward(target),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "find in room",
            setup: |app| {
                app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
                app.perform(Action::Search);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "global search",
            setup: |app| app.modal = Some(Modal::GlobalSearch(GlobalSearch::new(1))),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "context menu",
            setup: |app| {
                app.set_focus(Pane::Composer);
                app.open_menu_by_key();
            },
            has_esc_footer: false,
            backdrop_ignored: false,
        },
        Fixture {
            name: "quick reactions",
            setup: |app| {
                let mut messages = app.messages().iter();
                let newest = messages.rposition(|message| !message.is_system_or_marker());
                app.set_focus(Pane::Timeline);
                app.timeline.selected = newest;
                app.perform(Action::React);
            },
            has_esc_footer: false,
            backdrop_ignored: false,
        },
        Fixture {
            name: "ignored users",
            setup: |app| {
                app.modal = Some(Modal::IgnoredUsers(IgnoredUsersPopup::new(&[
                    "@bob:example.org".to_owned(),
                ])));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "report form",
            setup: |app| {
                app.modal = Some(Modal::Report(ReportForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    Some("@bob:example.org".into()),
                    "Bob".into(),
                    false,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "pinned popup",
            setup: |app| {
                app.modal = Some(Modal::Pinned(PinnedPopup::open(
                    "!room:example.org".into(),
                    "Room".into(),
                    true,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "reason confirm",
            setup: |app| {
                app.modal = Some(Modal::ReasonConfirm(ReasonConfirmPopup::ban(
                    "!room:example.org".into(),
                    "@bob:example.org".into(),
                    "Bob".into(),
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions list",
            setup: |app| app.modal = Some(Modal::Sessions(Box::default())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions rename",
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Rename(Rename {
                        device_id: "DEV".into(),
                        name: LineEdit::from("laptop"),
                        request: None,
                        error: None,
                    }),
                    ..SessionsPopup::default()
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions sign out",
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::SignOut(SignOut {
                        device_id: "DEV".into(),
                        label: "laptop".into(),
                        request: None,
                        password: None,
                        web: None,
                        error: None,
                        on_confirm: false,
                    }),
                    ..SessionsPopup::default()
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant asking",
            setup: |app| add_device(app, Step::Asking),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant refused",
            setup: |app| add_device(app, Step::Refused(Refusal::KeysMissing)),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant code",
            setup: |app| add_device(app, Step::Code(Modules::new(&[7; 118]).unwrap())),
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant digits",
            setup: |app| {
                let mut grant = Grant::new(Some(1), Step::Making);
                grant.ask_digits();
                add_device(app, grant.step);
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant approve",
            setup: |app| {
                add_device(
                    app,
                    Step::Approve {
                        address: "https://account.example.org/link?code=ABCD-EFGH".into(),
                        at_login_server: false,
                        focus: 0,
                        opened: false,
                    },
                );
            },
            has_esc_footer: true,
            backdrop_ignored: true,
        },
        Fixture {
            name: "sessions grant done",
            setup: |app| add_device(app, Step::Done),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "sessions grant ended",
            setup: |app| add_device(app, Step::Ended(GrantEnd::WrongDigits)),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys status",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Status,
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys export",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Export(ExportForm::new(Path::new("keys.txt"))),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys import",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Import(ImportForm::new()),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys set up recovery",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, false)),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // The hint after login: Esc is "Not now", which closes it.
        Fixture {
            name: "keys set up recovery hint",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, true)),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Under way: Esc steps back to the status page, and the request goes on.
        Fixture {
            name: "keys set up recovery busy",
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(true, false);
                form.request = Some(1);
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(form),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keys set up recovery password",
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(false, false);
                form.step = crate::recovery::SetUpStep::Password {
                    field: crate::lineedit::LineEdit::secret(),
                    rejected: true,
                };
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::SetUp(form),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // The key: neither Esc nor a stray tap takes it away, and the footer offers no
        // Esc.
        Fixture {
            name: "keys recovery key",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Key(test_shown_key()),
                    focus: None,
                })));
            },
            has_esc_footer: false,
            backdrop_ignored: true,
        },
        // The switch: its recovery key is typed, Esc steps back to the status page.
        Fixture {
            name: "keys catch messages",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Catch(crate::catching::CatchForm::open(Some(
                        crate::matrix::Catching::Off,
                    ))),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Offered while the new recovery key is at hand: Esc is "Not now".
        Fixture {
            name: "keys catch messages offer",
            setup: |app| {
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Catch(crate::catching::CatchForm::offer(
                        test_shown_key().key().clone(),
                    )),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Naming its file: Esc steps back to the key.
        Fixture {
            name: "keys recovery key saving",
            setup: |app| {
                let mut shown = test_shown_key();
                shown.save = Some(crate::recovery::SaveForm {
                    path: crate::lineedit::LineEdit::from("recovery-key.txt"),
                    focus: 0,
                    request: None,
                    error: None,
                });
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: KeysStage::Key(shown),
                    focus: None,
                })));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "poll form",
            setup: |app| {
                app.modal = Some(Modal::PollForm(PollFormPopup::create(
                    "!room:example.org".into(),
                    "Lunch?",
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "poll vote",
            setup: |app| {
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
                app.modal = Some(Modal::PollVote(PollVotePopup::from_poll(
                    "!room:example.org".into(),
                    "$poll".into(),
                    &poll,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "stickers",
            setup: |app| {
                let catalog = EmoteCatalog {
                    packs: vec![EmotePack {
                        id: "!room:example.org".into(),
                        name: "Pack".into(),
                        emojis: Vec::new(),
                        stickers: vec![StickerItem {
                            shortcode: "cat".into(),
                            name: "cat".into(),
                            url: "mxc://example.org/cat".into(),
                            pack_name: "Pack".into(),
                            dimensions: None,
                            size: None,
                            mime: None,
                        }],
                        ..EmotePack::default()
                    }],
                };
                app.modal = Some(Modal::Stickers(StickerPicker::new(
                    "!room:example.org".into(),
                    "",
                    &catalog,
                    false,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "threads",
            setup: |app| {
                app.modal = Some(Modal::Threads(ThreadsPopup::new(
                    "!room:example.org".into(),
                    "Room".into(),
                    1,
                    vec![ThreadInfo {
                        root: "$a".into(),
                        sender: "Ann".into(),
                        text: "hi".into(),
                        replies: 1,
                        latest_sender: None,
                        latest_when: None,
                        unread: false,
                        mine: false,
                    }],
                    crate::modal::ThreadsLoad::Done,
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keywords",
            setup: |app| {
                app.modal = Some(Modal::Keywords(KeywordsPopup::new(Some((
                    vec!["lunch".into()],
                    1,
                )))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "keywords confirm",
            setup: |app| {
                let popup = KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
                app.modal = Some(Modal::Keywords(popup));
                app.set_window_asks(Some(About::Keyword("lunch".into())));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "identities",
            setup: |app| {
                let room = app.room().map(|room| room.id.clone()).unwrap_or_default();
                let watch = app.identities.watch(room);
                app.identities.listed(watch, changed_people(), 2);
                app.perform(Action::IdentityChanges);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "doctor",
            setup: |app| app.perform(Action::Doctor),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "crash note",
            setup: |app| {
                app.set_crash_note(Some(crate::crash::format_note(
                    crate::platform::Platform::Terminal,
                    crate::crash::CrashPart::Ui,
                    Some("717c556 (release)"),
                    Some("x86_64-unknown-linux-gnu"),
                    Some("engine/src/ui/timeline.rs"),
                    Some(412),
                    Some(1_797_430_925),
                )));
                app.perform(Action::ShowCrashNote);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved list",
            setup: |app| app.modal = Some(Modal::Saved(SavedPopup::list())),
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved remind form",
            setup: |app| {
                app.modal = Some(Modal::Saved(SavedPopup::form(RemindForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    true,
                ))));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "saved remind form from list",
            setup: |app| {
                let mut popup = SavedPopup::list();
                popup.stage = crate::saved::Stage::Remind(Box::new(RemindForm::new(
                    "!room:example.org".into(),
                    "$e".into(),
                    true,
                )));
                popup.form_only = false;
                app.modal = Some(Modal::Saved(popup));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "collect archive asking",
            setup: |app| {
                let (handle, _commands) = MatrixHandle::for_test();
                app.matrix = Some(handle);
                app.focus = Pane::Timeline;
                app.timeline.selected = Some(0);
                app.perform(Action::ArchiveRoom);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "gallery list",
            setup: |app| {
                app.focus = Pane::Timeline;
                app.perform(Action::OpenGallery);
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "toast details popup",
            setup: |app| {
                app.modal = Some(Modal::Toast(crate::modal::ToastPopup::new(
                    "Notifications: blocked by browser; allow them in site settings",
                )));
            },
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        // Non-modal overlays: Help (has Esc footer + backdrop) and Picture viewer
        // (backdrop covers the whole area).
        Fixture {
            name: "help overlay",
            setup: |app| app.help_open = true,
            has_esc_footer: true,
            backdrop_ignored: false,
        },
        Fixture {
            name: "picture viewer",
            setup: |app| {
                app.images.open_viewer(&ImageInfo {
                    key: DEMO_IMAGE.to_owned(),
                    source: ImageSource::Demo,
                    name: "photo.png".to_owned(),
                    caption: None,
                    dimensions: Some((10, 10)),
                    size: Some(10),
                    mime: None,
                    sticker: false,
                    blurhash: None,
                    animated: None,
                });
            },
            has_esc_footer: false,
            backdrop_ignored: false,
        },
    ]
}
