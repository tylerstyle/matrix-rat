//! Every text field of the app, one [`Case`] each: how it comes to have the keys, what a shell is
//! told of it then, and what is to happen when something is typed. A new field needs one here.

use std::path::Path;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::question::About;
use crate::app::text_field::{EnterHint, LineKind, TextKind};
use crate::catching::CatchForm;
use crate::devices::{
    ExportForm, ImportForm, KeysPopup, KeysStage, Rename, SessionStage, SessionsPopup, SignOut,
};
use crate::grant::{Grant, Step};
use crate::lineedit::LineEdit;
use crate::manage::{
    BanPrompt, Confirm, InfoPopup, InfoRow, NewPopup, OnTop, SettingSubview, Stage as NewStage,
};
use crate::matrix::{
    EmoteCatalog, EmotePack, RoomDetails, RoomSettingsPower, StickerItem, UserMatch,
};
use crate::modal::{
    EmojiPicker, IgnoredUsersPopup, LoginForm, Modal, Pick, PollFormPopup, PollFormSlot,
    ReasonConfirmPopup, RecoveryForm, ReportForm, SettingsMenu, StickerPicker, ThreadsPopup,
};
use crate::model::{RoomKind, ThreadInfo};
use crate::palette::{Category, ForwardTarget, Palette, Pick as RoomPick, PickItem};
use crate::people::{OwnProfilePopup, UserInfoPopup};
use crate::saved::{RemindForm, SavedPopup, Stage as SavedStage};
use crate::verify::VerifyPopup;

const URL: TextKind = TextKind::Line(LineKind::Url);

pub(in crate::app::text_field) const SEARCH: TextKind = TextKind::Line(LineKind::Search);

const USERNAME: TextKind = TextKind::Line(LineKind::Username);

const PROSE: TextKind = TextKind::Line(LineKind::Prose);

const NAME: TextKind = TextKind::Line(LineKind::Name);

pub(in crate::app::text_field) const IDENT: TextKind = TextKind::Line(LineKind::Identifier);

pub(in crate::app::text_field) const LOGIN_PW: TextKind = TextKind::ACCOUNT_PASSWORD;

pub(in crate::app::text_field) const ONEOFF_PW: TextKind = TextKind::PASSPHRASE;

pub(in crate::app::text_field) const RECOVERY: TextKind = TextKind::RECOVERY_KEY;

/// One text target: how to get it into focus, what `text_focus` says of it then, what
/// is typed into it, and the mark its hook leaves (none before the edit, there after).
pub(in crate::app::text_field) struct Case {
    pub(in crate::app::text_field) setup: fn(&mut App),
    pub(in crate::app::text_field) kind: TextKind,
    pub(in crate::app::text_field) label: &'static str,
    pub(in crate::app::text_field) text: &'static str,
    pub(in crate::app::text_field) cursor: usize,
    pub(in crate::app::text_field) submit: &'static str,
    pub(in crate::app::text_field) enter: EnterHint,
    pub(in crate::app::text_field) typed: &'static str,
    pub(in crate::app::text_field) hook: Option<fn(&App) -> bool>,
}

pub(in crate::app::text_field) fn secret(text: &str) -> LineEdit {
    let mut field = LineEdit::secret();
    field.set(text);
    field
}

pub(in crate::app::text_field) fn info(app: &mut App) -> &mut InfoPopup {
    if !matches!(app.modal, Some(Modal::RoomInfo(_))) {
        app.modal = Some(Modal::RoomInfo(Box::new(InfoPopup::new(
            "!room:example.org",
            "Room",
            RoomKind::Room,
        ))));
    }
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info,
        _ => unreachable!(),
    }
}

pub(in crate::app::text_field) fn new_popup(app: &mut App, stage: NewStage) -> &mut NewPopup {
    app.modal = Some(Modal::New(Box::new(NewPopup::new(stage))));
    match &mut app.modal {
        Some(Modal::New(popup)) => popup,
        _ => unreachable!(),
    }
}

pub(in crate::app::text_field) fn login(slot: usize) -> LoginForm {
    let mut form = LoginForm::new(None);
    form.homeserver.set("example.org");
    form.username.set("al");
    form.password = secret("pw");
    form.focus_slot(slot);
    form
}

pub(in crate::app::text_field) fn own_profile(app: &mut App, slot: usize) {
    let mut form = OwnProfilePopup::new(Some("@me:example.org".into()), None);
    form.set_focus(slot);
    form.display_name.set("Me");
    form.error = Some("taken".into());
    form.notice = Some("saved".into());
    app.modal = Some(Modal::OwnProfile(form));
}

pub(in crate::app::text_field) fn keys(stage: KeysStage) -> Option<Modal> {
    Some(Modal::Keys(Box::new(KeysPopup { stage, focus: None })))
}

pub(in crate::app::text_field) fn poll_form(app: &mut App, slot: PollFormSlot) {
    let mut form = PollFormPopup::create("!room:example.org".into(), "Lunch?");
    form.focus = form.slots().iter().position(|s| *s == slot).unwrap();
    form.error = Some("no answers".into());
    app.modal = Some(Modal::PollForm(form));
}

pub(in crate::app::text_field) fn thread(root: &str, text: &str) -> ThreadInfo {
    ThreadInfo {
        root: root.into(),
        sender: "Ann".into(),
        text: text.into(),
        replies: 1,
        latest_sender: None,
        latest_when: None,
        unread: false,
        mine: false,
    }
}

pub(in crate::app::text_field) fn sticker(code: &str) -> StickerItem {
    StickerItem {
        shortcode: code.into(),
        name: code.into(),
        url: format!("mxc://example.org/{code}"),
        pack_name: "Pack".into(),
        dimensions: None,
        size: None,
        mime: None,
    }
}

pub(in crate::app::text_field) fn pick_items() -> Vec<PickItem> {
    vec![PickItem {
        id: "!rats:example.org".into(),
        name: "Rats".into(),
        hint: None,
        category: Category::Room,
    }]
}

/// A person found by the search for "@bo", and picked with the arrow keys.
pub(in crate::app::text_field) fn picked_person(popup: &mut NewPopup) {
    popup.user.set("@bo");
    popup.user_results.push(UserMatch {
        user_id: "@bob:example.org".into(),
        display_name: None,
        avatar: None,
    });
    popup.go_user_search(crate::lists::Move::Down);
}

pub(in crate::app::text_field) fn cases() -> Vec<Case> {
    vec![
        // Without a popup.
        Case {
            setup: |app| app.composer.set_text("hi"),
            kind: TextKind::Composer,
            label: "Message",
            text: "hi",
            cursor: 2,
            submit: "Send",
            enter: EnterHint::Send,
            typed: "hi there",
            hook: None,
        },
        Case {
            setup: |app| {
                app.focus = Pane::Sidebar;
                app.sidebar.filter.set("ru");
                app.sidebar.cursor = 1;
            },
            kind: SEARCH,
            label: "Filter rooms",
            text: "ru",
            cursor: 2,
            submit: "Open",
            enter: EnterHint::Go,
            typed: "rus",
            hook: Some(|app| app.sidebar.cursor == 0 && app.sidebar.reveal_cursor),
        },
        // The popups' fields.
        Case {
            setup: |app| app.modal = Some(Modal::Login(login(0))),
            kind: URL,
            label: "Homeserver",
            text: "example.org",
            cursor: 11,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "example.com",
            hook: None,
        },
        Case {
            setup: |app| app.modal = Some(Modal::Login(login(1))),
            kind: USERNAME,
            label: "Username",
            text: "al",
            cursor: 2,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "alice",
            hook: None,
        },
        Case {
            setup: |app| {
                let mut form = login(2);
                form.set_attempt_error("wrong password".into());
                app.modal = Some(Modal::Login(form));
            },
            kind: LOGIN_PW,
            label: "Password",
            text: "pw",
            cursor: 2,
            submit: "Log in",
            enter: EnterHint::Go,
            typed: " hunter2 ",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
            ),
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::Recovery(RecoveryForm {
                    key: secret("EsTc"),
                    ..RecoveryForm::default()
                }));
            },
            kind: RECOVERY,
            label: "Recovery key",
            text: "EsTc",
            cursor: 4,
            submit: "Unlock",
            enter: EnterHint::Go,
            typed: "EsTc 1234",
            hook: None,
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::Settings(SettingsMenu {
                    editing: Some(LineEdit::from("~/Down")),
                    ..SettingsMenu::default()
                }));
            },
            kind: IDENT,
            label: crate::modal::Setting::ALL[0].label(),
            text: "~/Down",
            cursor: 6,
            submit: "Save",
            enter: EnterHint::Done,
            typed: "~/Downloads",
            hook: None,
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
                    0,
                    "$event:example.org".into(),
                )));
            },
            kind: SEARCH,
            label: "Find emoji",
            text: "",
            cursor: 0,
            submit: "Pick",
            enter: EnterHint::Done,
            typed: "rat",
            hook: Some(|app| match &app.modal {
                Some(Modal::Emoji(picker)) => {
                    picker.selected() == Some(Pick::Unicode(emojis::get("🐀").unwrap()))
                }
                _ => false,
            }),
        },
        Case {
            setup: |app| app.perform(Action::OpenPalette),
            kind: SEARCH,
            label: "Find a command",
            text: "",
            cursor: 0,
            submit: "Run",
            enter: EnterHint::Go,
            typed: "no such thing at all",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
            ),
        },
        // The palette as a room or space picker: called what its title says.
        Case {
            setup: |app| {
                let target = ForwardTarget {
                    from_room_id: "!here:example.org".into(),
                    event_id: "$event".into(),
                    preview: "lunch?".into(),
                };
                app.modal = Some(Modal::Palette(Palette::open_pick(
                    &pick_items(),
                    RoomPick::Forward(target),
                )));
            },
            kind: SEARCH,
            label: "Forward to room",
            text: "",
            cursor: 0,
            submit: "Forward",
            enter: EnterHint::Send,
            typed: "no such room at all",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
            ),
        },
        Case {
            setup: |app| {
                let pick = RoomPick::IntoSpace {
                    space_id: "!space:example.org".into(),
                    space_name: "Space".into(),
                    back: None,
                };
                app.modal = Some(Modal::Palette(Palette::open_pick(&pick_items(), pick)));
            },
            kind: SEARCH,
            label: "Add a room to the space",
            text: "",
            cursor: 0,
            submit: "Add",
            enter: EnterHint::Done,
            typed: "no such room at all",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
            ),
        },
        Case {
            setup: |app| {
                let pick = RoomPick::ToSpace {
                    room_id: "!room:example.org".into(),
                    room_name: "Room".into(),
                    back: None,
                };
                app.modal = Some(Modal::Palette(Palette::open_pick(&pick_items(), pick)));
            },
            kind: SEARCH,
            label: "Add to a space",
            text: "",
            cursor: 0,
            submit: "Add",
            enter: EnterHint::Done,
            typed: "no such space at all",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Palette(p)) if p.filtered.is_empty()),
            ),
        },
        Case {
            setup: |app| {
                // The bar opens only where it can be drawn.
                app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
                app.perform(Action::Search);
            },
            kind: SEARCH,
            label: "Find in room",
            text: "",
            cursor: 0,
            submit: "Find",
            enter: EnterHint::Search,
            typed: "event cache",
            hook: Some(|app| matches!(&app.modal, Some(Modal::Search(bar)) if bar.hit.is_some())),
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::GlobalSearch(
                    crate::app::global_search::GlobalSearch::new(1),
                ));
            },
            kind: SEARCH,
            label: "Search messages",
            text: "",
            cursor: 0,
            submit: "Search",
            enter: EnterHint::Search,
            typed: "lunch",
            hook: Some(|app| app.search_gen > 0),
        },
        Case {
            setup: |app| {
                let mut verify = VerifyPopup::set_up();
                verify.password = Some(secret("pw"));
                verify.field_focused = true;
                app.modal = Some(Modal::Verify(verify));
            },
            kind: LOGIN_PW,
            label: "Password",
            text: "pw",
            cursor: 2,
            submit: "Set up",
            enter: EnterHint::Go,
            typed: "pw2",
            hook: None,
        },
        Case {
            // An address in Browse's search: Enter shows that room, nothing is searched.
            setup: |app| {
                let popup = new_popup(app, NewStage::Browse);
                popup.dir_query.set("#ro:example.org");
            },
            kind: SEARCH,
            label: "Search",
            text: "#ro:example.org",
            cursor: 15,
            submit: "Preview",
            enter: EnterHint::Go,
            typed: "@bob:example.org",
            // Now a person's: still nothing searched.
            hook: Some(|app| {
                matches!(
                    &app.modal,
                    Some(Modal::New(p)) if matches!(p.dir_address(), Some(crate::manage::BrowseTarget::Person(_)))
                        && !p.dir_searching
                ) && app.dir_search_debounce.is_none()
            }),
        },
        Case {
            // A person's: Enter opens their profile.
            setup: |app| {
                let popup = new_popup(app, NewStage::Browse);
                popup.dir_query.set("@bo:example.org");
            },
            kind: SEARCH,
            label: "Search",
            text: "@bo:example.org",
            cursor: 15,
            submit: "Open profile",
            enter: EnterHint::Go,
            typed: "#room:example.org",
            // Now a room's.
            hook: Some(|app| {
                matches!(
                    &app.modal,
                    Some(Modal::New(p)) if matches!(p.dir_address(), Some(crate::manage::BrowseTarget::Room { .. }))
                        && !p.dir_searching
                ) && app.dir_search_debounce.is_none()
            }),
        },
        Case {
            setup: |app| {
                new_popup(app, NewStage::Direct);
            },
            kind: IDENT,
            label: "User ID",
            text: "",
            cursor: 0,
            submit: "Start chat",
            enter: EnterHint::Go,
            typed: "@bob",
            hook: Some(|app| app.user_search_gen > 0),
        },
        Case {
            setup: |app| {
                new_popup(app, NewStage::Invite);
            },
            kind: IDENT,
            label: "User ID",
            text: "",
            cursor: 0,
            submit: "Invite",
            enter: EnterHint::Go,
            typed: "@bob",
            hook: Some(|app| app.user_search_gen > 0),
        },
        // The first message, written while the chat is being made.
        Case {
            setup: |app| {
                let popup = new_popup(app, NewStage::Direct);
                popup.user.set("@bob:example.org");
                popup.message.set("Hello");
                popup.busy = Some("Starting the chat…");
            },
            kind: TextKind::Composer,
            label: "Message",
            text: "Hello",
            cursor: 5,
            submit: "Send",
            enter: EnterHint::Send,
            typed: "Hello Bob",
            hook: None,
        },
        // With a person picked from the search, Enter takes that person.
        Case {
            setup: |app| picked_person(new_popup(app, NewStage::Direct)),
            kind: IDENT,
            label: "User ID",
            text: "@bo",
            cursor: 3,
            submit: "Open profile",
            enter: EnterHint::Go,
            typed: "@bob",
            hook: Some(|app| app.user_search_gen > 0),
        },
        Case {
            setup: |app| picked_person(new_popup(app, NewStage::Invite)),
            kind: IDENT,
            label: "User ID",
            text: "@bo",
            cursor: 3,
            submit: "Pick",
            enter: EnterHint::Done,
            typed: "@bob",
            hook: Some(|app| app.user_search_gen > 0),
        },
        Case {
            setup: |app| {
                new_popup(app, NewStage::Browse).focus = NewPopup::DIR_SEARCH;
            },
            kind: SEARCH,
            label: "Search",
            text: "",
            cursor: 0,
            submit: "Search",
            enter: EnterHint::Search,
            typed: "rust",
            hook: Some(|app| app.dir_search_gen > 0),
        },
        Case {
            setup: |app| {
                new_popup(app, NewStage::Browse).focus = NewPopup::DIR_SERVER;
            },
            kind: URL,
            label: "Server",
            text: "",
            cursor: 0,
            submit: "Search",
            enter: EnterHint::Search,
            typed: "example.org",
            hook: Some(|app| app.dir_search_gen > 0),
        },
        Case {
            setup: |app| {
                let popup = new_popup(app, NewStage::Create);
                popup.focus = NewPopup::TOPIC;
                popup.error = Some("Give the room a name.".into());
            },
            kind: PROSE,
            label: "Topic",
            text: "",
            cursor: 0,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "Lunch plans",
            hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
        },
        Case {
            setup: |app| {
                // A public room's address, in the slot of a private room's switch.
                let popup = new_popup(app, NewStage::Create);
                popup.public = true;
                popup.focus = NewPopup::EXTRA;
                popup.alias.set("lunch");
                popup.error = Some("That address is taken.".into());
            },
            kind: IDENT,
            label: "Address",
            text: "lunch",
            cursor: 5,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "lunch-plans",
            hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
        },
        Case {
            setup: |app| {
                let popup = new_popup(app, NewStage::CreateSpace);
                popup.name.set("Rats");
                popup.error = Some("Give the space a name.".into());
            },
            kind: NAME,
            label: "Name",
            text: "Rats",
            cursor: 4,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "Rat club",
            hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
        },
        Case {
            setup: |app| {
                // No preview to go by: Join, Ask to join and Cancel, after the reason.
                let popup = new_popup(app, NewStage::Preview);
                assert!(popup.preview_has_reason());
                popup.error = Some("Could not ask to join.".into());
            },
            kind: PROSE,
            label: "Reason",
            text: "",
            cursor: 0,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "Ann sent me",
            hook: Some(|app| matches!(&app.modal, Some(Modal::New(p)) if p.error.is_none())),
        },
        Case {
            setup: |app| {
                info(app).on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
            },
            kind: PROSE,
            label: "Topic",
            text: "old",
            cursor: 3,
            submit: "Save",
            enter: EnterHint::Done,
            typed: "new topic",
            hook: None,
        },
        Case {
            setup: |app| {
                let info = info(app);
                info.details = Some(crate::matrix::RoomDetails {
                    name: "Room".into(),
                    members: vec![crate::matrix::RoomMember::default()],
                    ..crate::matrix::RoomDetails::default()
                });
                app.set_window_asks(Some(About::Row(Confirm::Leave)));
            },
            kind: SEARCH,
            label: "Filter",
            text: "",
            cursor: 0,
            submit: "Select",
            enter: EnterHint::Go,
            typed: "bob",
            hook: Some(|app| app.window_asks().is_none()),
        },
        Case {
            setup: |app| {
                info(app).on_top =
                    OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
            },
            kind: PROSE,
            label: "Reason",
            text: "",
            cursor: 0,
            submit: "Ban",
            enter: EnterHint::Go,
            typed: "spam",
            hook: None,
        },
        Case {
            setup: |app| {
                let mut popup = UserInfoPopup::new(
                    "@bob:example.org".into(),
                    Some("!room:example.org".into()),
                    Some("Bob".into()),
                    None,
                    false,
                    0,
                    1,
                    1,
                    true,
                );
                popup.on_top =
                    OnTop::Reason(BanPrompt::new("@bob:example.org".into(), "Bob".into()));
                app.modal = Some(Modal::UserInfo(Box::new(popup)));
            },
            kind: PROSE,
            label: "Reason",
            text: "",
            cursor: 0,
            submit: "Ban",
            enter: EnterHint::Go,
            typed: "spam",
            hook: None,
        },
        Case {
            setup: |app| {
                let mut popup = IgnoredUsersPopup::new(&[
                    "@ann:example.org".to_owned(),
                    "@bob:example.org".to_owned(),
                ]);
                popup.place.scroll = 1;
                app.modal = Some(Modal::IgnoredUsers(popup));
            },
            kind: SEARCH,
            label: "Filter",
            text: "",
            cursor: 0,
            submit: "Unignore",
            enter: EnterHint::Go,
            typed: "bob",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::IgnoredUsers(p))
                    if p.filtered.len() == 1 && p.place.scroll == 0)
            }),
        },
        Case {
            setup: |app| {
                let mut form = ReportForm::new(
                    "!room:example.org".into(),
                    "$event:example.org".into(),
                    Some("@bob:example.org".into()),
                    "Bob".into(),
                    false,
                );
                form.error = Some("too long".into());
                app.modal = Some(Modal::Report(form));
            },
            kind: PROSE,
            label: "Reason",
            text: "",
            cursor: 0,
            submit: "Report",
            enter: EnterHint::Send,
            typed: "spam",
            hook: Some(|app| matches!(&app.modal, Some(Modal::Report(f)) if f.error.is_none())),
        },
        Case {
            setup: |app| {
                let mut popup = ReasonConfirmPopup::ban(
                    "!room:example.org".into(),
                    "@bob:example.org".into(),
                    "Bob".into(),
                );
                popup.error = Some("not allowed".into());
                app.modal = Some(Modal::ReasonConfirm(popup));
            },
            kind: PROSE,
            label: "Reason",
            text: "",
            cursor: 0,
            submit: "Ban",
            enter: EnterHint::Go,
            typed: "spam",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::ReasonConfirm(p)) if p.error.is_none()),
            ),
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Rename(Rename {
                        device_id: "DEV".into(),
                        name: LineEdit::from("laptop"),
                        request: None,
                        error: Some("refused".into()),
                    }),
                    ..SessionsPopup::default()
                })));
            },
            kind: NAME,
            label: "Name",
            text: "laptop",
            cursor: 6,
            submit: "Rename",
            enter: EnterHint::Done,
            typed: "old laptop",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Sessions(p))
                    if matches!(&p.stage, SessionStage::Rename(r) if r.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::SignOut(SignOut {
                        device_id: "DEV".into(),
                        label: "laptop".into(),
                        request: None,
                        password: Some(LineEdit::secret()),
                        web: None,
                        error: Some("wrong password".into()),
                        on_confirm: false,
                    }),
                    ..SessionsPopup::default()
                })));
            },
            kind: LOGIN_PW,
            label: "Password",
            text: "",
            cursor: 0,
            submit: "Sign out",
            enter: EnterHint::Go,
            typed: "hunter2",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Sessions(p))
                    if matches!(&p.stage, SessionStage::SignOut(s) if s.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let mut grant = Grant::new(Some(1), Step::Making);
                grant.ask_digits();
                if let Some(digits) = grant.digits_mut() {
                    digits.error = Some("both");
                }
                app.modal = Some(Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Grant(Box::new(grant)),
                    ..SessionsPopup::default()
                })));
            },
            kind: IDENT,
            label: "Digits",
            text: "",
            cursor: 0,
            submit: "Send",
            enter: EnterHint::Go,
            typed: "42",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Sessions(p))
                    if matches!(&p.stage, SessionStage::Grant(g)
                        if g.digits().is_some_and(|d| d.error.is_none())))
            }),
        },
        Case {
            setup: |app| {
                let mut digits = crate::grant::Digits::new();
                digits.error = Some("both");
                let mut code = crate::qr_login::QrLogin::new(1);
                code.go(crate::qr_login::Step::Digits(digits));
                let mut form = LoginForm::new(None);
                form.show_code(code);
                app.modal = Some(Modal::Login(form));
            },
            kind: IDENT,
            label: "Digits",
            text: "",
            cursor: 0,
            submit: "Send",
            enter: EnterHint::Go,
            typed: "42",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Login(form))
                    if form.code.as_ref().and_then(|code| code.digits())
                        .is_some_and(|d| d.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let mut form = ExportForm::new(Path::new("keys.txt"));
                form.focus = 0;
                form.error = Some("exists".into());
                app.modal = keys(KeysStage::Export(form));
            },
            kind: IDENT,
            label: "File",
            text: "keys.txt",
            cursor: 8,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "keys-2.txt",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p))
                    if matches!(&p.stage, KeysStage::Export(f) if f.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let mut form = ExportForm::new(Path::new("keys.txt"));
                form.passphrase = secret("pass");
                form.error = Some("too short".into());
                app.modal = keys(KeysStage::Export(form));
            },
            kind: ONEOFF_PW,
            label: "Passphrase",
            text: "pass",
            cursor: 4,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "passphrase",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p))
                    if matches!(&p.stage, KeysStage::Export(f) if f.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let mut form = ExportForm::new(Path::new("keys.txt"));
                form.focus = 2;
                app.modal = keys(KeysStage::Export(form));
            },
            kind: ONEOFF_PW,
            label: "Once more",
            text: "",
            cursor: 0,
            submit: "Export",
            enter: EnterHint::Go,
            typed: "passphrase",
            hook: None,
        },
        Case {
            setup: |app| {
                let mut form = ImportForm::new();
                form.path.set("old.txt");
                form.focus = 0;
                form.error = Some("no such file".into());
                app.modal = keys(KeysStage::Import(form));
            },
            kind: IDENT,
            label: "File",
            text: "old.txt",
            cursor: 7,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "keys.txt",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p))
                    if matches!(&p.stage, KeysStage::Import(f) if f.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let mut form = ImportForm::new();
                form.focus = 1;
                form.error = Some("wrong".into());
                app.modal = keys(KeysStage::Import(form));
            },
            kind: ONEOFF_PW,
            label: "Passphrase",
            text: "",
            cursor: 0,
            submit: "Import",
            enter: EnterHint::Go,
            typed: "passphrase",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p))
                    if matches!(&p.stage, KeysStage::Import(f) if f.error.is_none()))
            }),
        },
        Case {
            setup: |app| {
                let key = crate::matrix::RecoveryKey::new("EsTx Test Key1".to_owned());
                let mut shown = crate::recovery::ShownKey::new(key, false, false);
                shown.save = Some(crate::recovery::SaveForm {
                    path: LineEdit::from("key.txt"),
                    focus: 0,
                    request: None,
                    error: Some("exists".into()),
                });
                app.modal = keys(KeysStage::Key(shown));
            },
            kind: IDENT,
            label: "File",
            text: "key.txt",
            cursor: 7,
            submit: "Save",
            enter: EnterHint::Go,
            typed: "key-2.txt",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p)) if matches!(
                    &p.stage,
                    KeysStage::Key(k) if k.save.as_ref().is_some_and(|save| save.error.is_none())
                ))
            }),
        },
        Case {
            setup: |app| {
                let mut form = crate::recovery::SetUpForm::new(false, false);
                form.step = crate::recovery::SetUpStep::Password {
                    field: LineEdit::secret(),
                    rejected: true,
                };
                app.modal = keys(KeysStage::SetUp(form));
            },
            kind: LOGIN_PW,
            label: "Password",
            text: "",
            cursor: 0,
            submit: "Continue",
            enter: EnterHint::Go,
            typed: "hunter2",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p)) if matches!(
                    &p.stage,
                    KeysStage::SetUp(f) if matches!(
                        f.step,
                        crate::recovery::SetUpStep::Password { rejected: false, .. }
                    )
                ))
            }),
        },
        Case {
            setup: |app| {
                let mut form = CatchForm::open(Some(crate::matrix::Catching::Off));
                if let crate::catching::CatchStep::Key { rejected, .. } = &mut form.step {
                    *rejected = true;
                }
                app.modal = keys(KeysStage::Catch(form));
            },
            kind: RECOVERY,
            label: "Recovery key",
            text: "",
            cursor: 0,
            submit: "Continue",
            enter: EnterHint::Go,
            typed: "EsTx",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keys(p)) if matches!(
                    &p.stage,
                    KeysStage::Catch(f) if matches!(
                        f.step,
                        crate::catching::CatchStep::Key { rejected: false, .. }
                    )
                ))
            }),
        },
        Case {
            setup: |app| own_profile(app, OwnProfilePopup::NAME_INPUT),
            kind: NAME,
            label: "Display name",
            text: "Me",
            cursor: 2,
            submit: "Save name",
            enter: EnterHint::Done,
            typed: "Me Myself",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::OwnProfile(f))
                    if f.dirty_name && f.error.is_none() && f.notice.is_none())
            }),
        },
        Case {
            setup: |app| own_profile(app, OwnProfilePopup::AVATAR_PATH),
            kind: IDENT,
            label: "Avatar file",
            text: "",
            cursor: 0,
            submit: "Set avatar",
            enter: EnterHint::Done,
            typed: "me.png",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::OwnProfile(f))
                    if !f.dirty_name && f.error.is_none() && f.notice.is_none())
            }),
        },
        Case {
            setup: |app| {
                info(app).on_top = OnTop::Page(SettingSubview::EncryptConfirm {
                    confirm: LineEdit::from("ENC"),
                    focus: 0,
                    error: Some("Type ENCRYPT".into()),
                });
            },
            kind: IDENT,
            label: "Type ENCRYPT",
            text: "ENC",
            cursor: 3,
            submit: "Turn on",
            enter: EnterHint::Go,
            typed: "ENCRYPT",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                    i.on_top.page(),
                    Some(SettingSubview::EncryptConfirm { error: None, .. })
                ))
            }),
        },
        Case {
            setup: |app| {
                info(app).on_top = OnTop::Page(SettingSubview::Picture {
                    path: LineEdit::new(),
                    focus: 0,
                    error: Some("not a picture".into()),
                    notice: Some("ready".into()),
                    picked: None,
                });
            },
            kind: IDENT,
            label: "Image path",
            text: "",
            cursor: 0,
            submit: "Set picture",
            enter: EnterHint::Done,
            typed: "room.png",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                    i.on_top.page(),
                    Some(SettingSubview::Picture { error: None, notice: None, .. })
                ))
            }),
        },
        Case {
            setup: |app| {
                let info = info(app);
                info.details = Some(RoomDetails {
                    settings_power: RoomSettingsPower {
                        can_aliases: true,
                        ..RoomSettingsPower::default()
                    },
                    local_aliases: vec!["#old:example.org".into()],
                    ..RoomDetails::default()
                });
                info.on_top = OnTop::Page(SettingSubview::Addresses {
                    input: LineEdit::new(),
                    focus: 0,
                    selected: 0,
                    error: Some("taken".into()),
                    notice: Some("created".into()),
                });
                app.set_window_asks(Some(About::Address("#old:example.org".into())));
            },
            kind: IDENT,
            label: "Address",
            text: "",
            cursor: 0,
            submit: "Create local",
            enter: EnterHint::Done,
            typed: "lunch",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::RoomInfo(i)) if matches!(
                    i.on_top.page(),
                    Some(SettingSubview::Addresses { error: None, notice: None, .. })
                )) && app.window_asks().is_none()
            }),
        },
        Case {
            setup: |app| poll_form(app, PollFormSlot::Question),
            kind: PROSE,
            label: "Question",
            text: "Lunch?",
            cursor: 6,
            submit: "Next",
            enter: EnterHint::Next,
            typed: "Lunch where?",
            hook: Some(|app| matches!(&app.modal, Some(Modal::PollForm(f)) if f.error.is_none())),
        },
        Case {
            setup: |app| poll_form(app, PollFormSlot::Answer(1)),
            kind: PROSE,
            label: "Answer",
            text: "",
            cursor: 0,
            submit: "Create poll",
            enter: EnterHint::Go,
            typed: "Pizza",
            hook: Some(|app| matches!(&app.modal, Some(Modal::PollForm(f)) if f.error.is_none())),
        },
        Case {
            setup: |app| {
                let catalog = EmoteCatalog {
                    packs: vec![EmotePack {
                        id: "!room:example.org".into(),
                        name: "Pack".into(),
                        emojis: Vec::new(),
                        stickers: vec![sticker("cat"), sticker("dog")],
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
            kind: SEARCH,
            label: "Filter",
            text: "",
            cursor: 0,
            submit: "Send",
            enter: EnterHint::Send,
            typed: "dog",
            hook: Some(
                |app| matches!(&app.modal, Some(Modal::Stickers(p)) if p.filtered.len() == 1),
            ),
        },
        Case {
            setup: |app| {
                let mut popup = ThreadsPopup::new(
                    "!room:example.org".into(),
                    "Room".into(),
                    1,
                    vec![thread("$a", "alpha thread"), thread("$b", "beta thread")],
                    crate::modal::ThreadsLoad::Done,
                );
                popup.place.selected = 1;
                app.modal = Some(Modal::Threads(popup));
            },
            kind: SEARCH,
            label: "Filter",
            text: "",
            cursor: 0,
            submit: "Open",
            enter: EnterHint::Go,
            typed: "alpha",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Threads(p))
                    if p.shown.len() == 1 && p.place.selected == 0)
            }),
        },
        Case {
            setup: |app| {
                let mut popup =
                    crate::keywords::KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
                popup.error = Some("already there".into());
                app.modal = Some(Modal::Keywords(popup));
                app.set_window_asks(Some(About::Keyword("lunch".into())));
            },
            kind: IDENT,
            label: "Keyword",
            text: "",
            cursor: 0,
            submit: "Add",
            enter: EnterHint::Done,
            typed: "dinner",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Keywords(p)) if p.error.is_none())
                    && app.window_asks().is_none()
            }),
        },
        Case {
            setup: |app| {
                let mut form = RemindForm::new(
                    "!room:example.org".into(),
                    "$event:example.org".into(),
                    false,
                );
                form.select(0);
                form.error = Some("not a time".into());
                app.modal = Some(Modal::Saved(SavedPopup::form(form)));
            },
            kind: IDENT,
            label: "Remind at",
            text: "",
            cursor: 0,
            submit: "Set",
            enter: EnterHint::Done,
            typed: "9:00",
            hook: Some(|app| {
                matches!(&app.modal, Some(Modal::Saved(p)) if matches!(
                    &p.stage,
                    SavedStage::Remind(f) if f.selected == RemindForm::TYPED && f.error.is_none()
                ))
            }),
        },
    ]
}

/// The fields of the windows and the room list's filter: all but the message box, which is the
/// first of the cases.
pub(in crate::app::text_field) fn lines() -> impl Iterator<Item = Case> {
    cases().into_iter().skip(1)
}
