use crate::action::Pane;
use crate::app::App;
use crate::app::text_field::TextKind;
use crate::app::text_field::tests::cases::{
    Case, RECOVERY, cases, info, lines, new_popup, own_profile,
};
use crate::app::text_field::tests::{demo, draw_at, edit, press, screen, shell};
use crate::devices::{KeysStage, SessionStage};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};
use crate::lineedit::LineEdit;
use crate::manage::{NewPopup, OnTop, RoleChooser, SettingSubview, Stage};
use crate::matrix::RoomDetails;
use crate::modal::{Modal, ReasonConfirmPopup, ReportForm};
use crate::people::OwnProfilePopup;
use crate::person::{Own, Person};

#[test]
fn paste_target_debug_omits_room_id() {
    let (mut app, _commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    let secret_room = "!secret_room_id_999:example.org";
    app.rooms[0].id = secret_room.to_owned();
    app.focus = Pane::Composer;
    let target = app.current_paste_target().expect("composer paste target");
    let dbg = format!("{target:?}");
    assert!(
        !dbg.contains(secret_room),
        "PasteTarget Debug must never contain room_id: {dbg}"
    );
    assert!(dbg.contains("has_room: true"), "{dbg}");
}

/// The ways text is pasted: by the terminal, by the key bar, and by the button "Paste
/// text", which most popups draw (else by the key bar again).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Terminal,
    KeyBar,
    Button,
}

/// True if the button was there.
fn paste(app: &mut App, way: Way, text: &str) -> bool {
    if way == Way::Terminal {
        app.on_event(InputEvent::Paste(text.to_owned()));
        return false;
    }
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(way == Way::KeyBar);
    draw_at(app, 100, 40);
    app.take_os_requests();
    let button = app.hits.rect_of(crate::ui::hit::HitId::PasteText);
    let button = button.filter(|_| way == Way::Button);
    match button {
        Some(rect) => {
            let left = crate::input::MouseButton::Left;
            press(app, left, (rect.x + 1, rect.y));
        }
        None => shell(app, ShellCommand::Paste),
    }
    let asked = app.take_os_requests();
    let [crate::app::OsRequest::ReadClipboard { id }] = asked.as_slice() else {
        panic!("the clipboard was not asked for: {asked:?}");
    };
    app.on_clipboard_paste(*id, text.to_owned());
    button.is_some()
}

/// Each field that holds a secret, empty, with each way to paste into it: what stands
/// there then of `text(case)`, and whether what was said of the last try is gone (None:
/// the case has nothing of the kind). And how many buttons there were.
fn into_secrets(
    text: impl Fn(&Case) -> &'static str,
    mut look: impl FnMut(&str, &Case, Option<String>, Option<bool>),
) -> usize {
    let mut buttons = 0;
    let mut secrets = 0;
    for (at, case) in cases().into_iter().enumerate() {
        if !matches!(case.kind, TextKind::Secret { .. }) {
            continue;
        }
        secrets += 1;
        for way in [Way::Terminal, Way::KeyBar, Way::Button] {
            let (mut app, _commands) = demo();
            (case.setup)(&mut app);
            match app.modal.as_mut() {
                Some(Modal::Login(form)) => form.password = LineEdit::secret(),
                Some(Modal::Recovery(form)) => form.key = LineEdit::secret(),
                Some(Modal::Verify(popup)) => popup.password = Some(LineEdit::secret()),
                Some(Modal::Keys(popup)) => {
                    if let KeysStage::Export(form) = &mut popup.stage {
                        form.passphrase = LineEdit::secret();
                    }
                }
                _ => {}
            }
            buttons += usize::from(paste(&mut app, way, text(&case)));
            let there = app.text_focus().map(|focus| focus.text().to_owned());
            let what = format!("{at} {}, by {way:?}", case.label);
            look(&what, &case, there, case.hook.map(|hook| hook(&app)));
        }
    }
    // The login, the recovery key, setting up cross-signing, signing a session out,
    // the passphrase of an export (twice) and of an import, setting up recovery, and
    // catching messages. A new one needs a case above.
    assert_eq!(secrets, 9);
    buttons
}

/// A paste of the terminal and one by the "Paste text" button or the key bar put the
/// same text into every field that holds a secret: a password or a passphrase as its
/// first line came, with every space, a recovery key whole. What was said of the last
/// try goes with either.
#[test]
fn every_secret_is_pasted_the_same_by_the_terminal_and_by_the_buttons() {
    let key = |case: &Case| case.kind == RECOVERY;
    let mut wrong = Vec::new();
    let buttons = into_secrets(
        |case| match key(case) {
            true => "EsTx 1234\n  ABCD EFGH\n",
            false => "  correct horse  \nnot this",
        },
        |what, case, there, cleared| {
            let given = match key(case) {
                true => "EsTx 1234 ABCD EFGH",
                false => "  correct horse  ",
            };
            if there.as_deref() != Some(given) {
                wrong.push((what.to_owned(), there));
            } else if cleared == Some(false) {
                wrong.push((format!("{what}: the error stayed"), None));
            }
        },
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
    // Not in the file popups of the keys.
    assert_eq!(buttons, 6);
}

/// A secret copied with an empty line before it: the line it is on is taken, rather than
/// nothing without a word.
#[test]
fn an_empty_first_line_is_no_secret_however_it_is_pasted() {
    let mut wrong = Vec::new();
    into_secrets(
        |_| "\r\n\n hunter2 \n",
        |what, _, there, _| {
            if there.as_deref() != Some(" hunter2 ") {
                wrong.push((what.to_owned(), there));
            }
        },
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A password may be made of spaces, a recovery key not.
#[test]
fn a_password_of_spaces_is_pasted_the_same_by_the_terminal_and_by_the_buttons() {
    let mut wrong = Vec::new();
    into_secrets(
        |_| "\r\n   \n",
        |what, case, there, _| {
            let given = if case.kind == RECOVERY { "" } else { "   " };
            if there.as_deref() != Some(given) {
                wrong.push((what.to_owned(), there));
            }
        },
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A paste that puts nothing in says nothing new: the reason why the last try failed
/// stays.
#[test]
fn a_paste_of_nothing_leaves_what_was_said_of_the_last_try() {
    let mut wrong = Vec::new();
    for nothing in ["", "\n\r\n", "\u{7}\n"] {
        into_secrets(
            |_| nothing,
            |what, _, there, cleared| {
                if there.as_deref() != Some("") || cleared == Some(true) {
                    wrong.push(format!("{what}: {nothing:?}"));
                }
            },
        );
    }
    assert!(wrong.is_empty(), "the error is gone: {wrong:#?}");
}

/// Whether a text is typed key by key, pasted, put in with the key bar or the button beside the
/// field, or comes from a phone's own text field: the same stands there after it, and the same
/// has happened to the window.
#[test]
fn every_way_into_a_field_does_the_same() {
    let mut wrong = Vec::new();
    for (at, case) in lines().enumerate() {
        // At the end of what stands there.
        let text = match case.text {
            "" => case.typed,
            _ => "7",
        };
        let after = |browser: bool, bar: bool, put_in: &dyn Fn(&mut App)| {
            let (mut app, _commands) = demo();
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(bar);
            }
            (case.setup)(&mut app);
            // (A browser is not told of its own emoji search, nor of a picture's field.)
            app.text_focus()?;
            put_in(&mut app);
            let field = app.text_focus()?;
            Some((
                field.text().to_owned(),
                field.cursor(),
                case.hook.map(|hook| hook(&app)),
                screen(&mut app),
            ))
        };
        let edit = |app: &mut App| {
            let whole = format!("{}{text}", case.text);
            edit(app, &whole, whole.len());
        };
        let type_it = |app: &mut App| {
            for letter in text.chars() {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char(letter),
                    KeyModifiers::NONE,
                )));
            }
        };
        let paste_by = |way| {
            move |app: &mut App| {
                paste(app, way, text);
            }
        };
        let mut look = |way: &str, browser, bar, put_in: &dyn Fn(&mut App)| {
            let by_edit = after(browser, bar, &edit);
            let by_it = after(browser, bar, put_in);
            assert!(browser || by_edit.is_some(), "{at} {}", case.label);
            if by_it != by_edit {
                wrong.push(format!(
                    "{at} {}, {way}:\n{by_it:#?}\nnot\n{by_edit:#?}",
                    case.label
                ));
            }
        };
        look("typed", false, false, &type_it);
        look("pasted", false, false, &paste_by(Way::Terminal));
        look("by the key bar", true, true, &paste_by(Way::KeyBar));
        look("by the button", true, false, &paste_by(Way::Button));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// Nothing goes in, so what was said of the last try stays, with its place in the window. For
/// every field, not only those of the secrets.
#[test]
fn a_paste_of_nothing_changes_no_field_and_no_window() {
    let mut wrong = Vec::new();
    for (at, case) in lines().enumerate() {
        for nothing in ["", "\n\r\n", "\u{7}\n"] {
            // (In a message, a line break is something.)
            if case.kind == TextKind::Composer && !nothing.is_empty() {
                continue;
            }
            let (mut app, _commands) = demo();
            (case.setup)(&mut app);
            let before = screen(&mut app);
            paste(&mut app, Way::Terminal, nothing);
            if case.hook.is_some_and(|hook| hook(&app)) || screen(&mut app) != before {
                wrong.push(format!("{at} {}: {nothing:?}", case.label));
            }
        }
    }
    assert!(wrong.is_empty(), "something changed: {wrong:#?}");
}

/// With the focus on a button of one's own profile a pasted text has no field to go to.
#[test]
fn a_paste_on_a_button_leaves_what_was_said_of_the_last_try() {
    let (mut app, _commands) = demo();
    own_profile(&mut app, OwnProfilePopup::SAVE_NAME);
    paste(&mut app, Way::Terminal, "Rat");
    let Some(Modal::OwnProfile(form)) = &app.modal else {
        panic!("the window is gone");
    };
    assert_eq!(form.display_name.as_str(), "Me");
    assert_eq!(form.error.as_deref(), Some("taken"));
    assert_eq!(form.notice.as_deref(), Some("saved"));
}

/// There is one text in these windows. A paste goes there from the buttons too, and takes the
/// focus along; one that puts nothing in leaves it where it is.
#[test]
fn a_reason_is_pasted_from_the_buttons_too() {
    let focus = |app: &App| match &app.modal {
        Some(Modal::Report(form)) => (form.focus == ReportForm::REASON, form.reason.to_string()),
        Some(Modal::ReasonConfirm(popup)) => (popup.on_reason(), popup.reason.to_string()),
        _ => panic!("no window with a reason"),
    };
    let windows = || {
        let mut report = ReportForm::new(
            "!room:example.org".into(),
            "$event:example.org".into(),
            Some("@bob:example.org".into()),
            "Bob".into(),
            false,
        );
        report.focus = report.submit_slot();
        let mut ban = ReasonConfirmPopup::ban(
            "!room:example.org".into(),
            "@bob:example.org".into(),
            "Bob".into(),
        );
        ban.step(1);
        [Modal::Report(report), Modal::ReasonConfirm(ban)]
    };
    for (pasted, there) in [
        ("\n", (false, String::new())),
        ("spam\n", (true, "spam".to_owned())),
    ] {
        for window in windows() {
            let (mut app, _commands) = demo();
            app.modal = Some(window);
            paste(&mut app, Way::Terminal, pasted);
            assert_eq!(focus(&app), there, "{:?}, {pasted:?}", app.modal);
        }
    }
}

/// The members can be seen behind the list of roles, but no key types there while it is open.
#[test]
fn a_paste_under_the_list_of_roles_goes_nowhere() {
    let (mut app, _commands) = demo();
    let member = crate::matrix::RoomMember::default();
    let own = Own {
        creator: true,
        level: 100,
        admins: 1,
    };
    let roles = RoleChooser::new(&Person::from_member(&member, true), own);
    let popup = info(&mut app);
    popup.details = Some(RoomDetails {
        members: vec![member],
        ..RoomDetails::default()
    });
    popup.on_top = OnTop::Roles(roles);
    paste(&mut app, Way::Terminal, "bob");
    let popup = info(&mut app);
    assert!(popup.on_top.roles().is_some(), "the list of roles closed");
    assert_eq!(popup.filter.as_str(), "");
}

/// Who may not change a room's addresses sees no field for a new one.
#[test]
fn a_paste_goes_into_no_field_that_is_not_there() {
    let (mut app, _commands) = demo();
    let popup = info(&mut app);
    popup.details = Some(RoomDetails::default());
    popup.on_top = OnTop::Page(SettingSubview::Addresses {
        input: LineEdit::new(),
        focus: 0,
        selected: 0,
        error: None,
        notice: None,
    });
    paste(&mut app, Way::Terminal, "lunch");
    let Some(SettingSubview::Addresses { input, .. }) = info(&mut app).on_top.page() else {
        panic!("the page is gone");
    };
    assert_eq!(input.as_str(), "");
}

/// The window waits for the answer to what was typed, or no longer does.
fn waits(app: &mut App, waits: bool) {
    let request = waits.then_some(1);
    match &mut app.modal {
        Some(Modal::Login(form)) => form.busy = waits.then(|| "Logging in…".into()),
        Some(Modal::Recovery(form)) => form.busy = waits,
        Some(Modal::Verify(popup)) => popup.field_focused = !waits,
        Some(Modal::Sessions(popup)) => match &mut popup.stage {
            SessionStage::SignOut(form) => form.request = request,
            _ => panic!("no secret is asked for here"),
        },
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Export(form) => form.request = request,
            KeysStage::Import(form) => form.request = request,
            KeysStage::SetUp(form) => form.request = request,
            KeysStage::Catch(form) => form.request = request,
            _ => panic!("no secret is asked for here"),
        },
        _ => panic!("no secret is asked for here"),
    }
}

const LATE: &str = "correct-horse-battery";

/// Where `LATE` shows although it must not.
fn leaked(app: &mut App) -> Vec<&'static str> {
    let field = app.text_focus().is_some_and(|f| f.text().contains(LATE));
    let toast = crate::app::tests::toast_text(app).is_some_and(|t| t.contains(LATE));
    let mut at = Vec::new();
    for (there, what) in [
        (field, "a field"),
        (app.composer.text().contains(LATE), "the message"),
        (app.sidebar.filter.contains(LATE), "the room list's filter"),
        (toast, "a toast"),
        (format!("{app:?}").contains(LATE), "the debug output"),
        (screen(app).contains(LATE), "the screen"),
    ] {
        if there {
            at.push(what);
        }
    }
    at
}

/// A secret that is pasted while its window waits for an answer has no field to go to. It does
/// not look for another one, and is not told.
#[test]
fn a_secret_for_a_field_that_waits_goes_nowhere() {
    let mut wrong = Vec::new();
    for case in lines().filter(|case| matches!(case.kind, TextKind::Secret { .. })) {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        waits(&mut app, true);
        paste(&mut app, Way::Terminal, LATE);
        let mut at = leaked(&mut app);
        waits(&mut app, false);
        if app.text_focus().unwrap().text() != case.text {
            at.push("its own field");
        }
        if !at.is_empty() {
            wrong.push((case.label, at));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The clipboard was asked for a password, and answers when the keys go somewhere else: the
/// password goes into no other field, and is not told.
#[test]
fn a_secret_that_comes_late_goes_into_no_other_field() {
    let (mut wrong, mut same) = (Vec::new(), 0);
    for asked in lines().filter(|case| matches!(case.kind, TextKind::Secret { .. })) {
        for (at, now) in cases().into_iter().enumerate() {
            let (mut app, _commands) = demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            (asked.setup)(&mut app);
            let wanted = app.current_paste_target();
            shell(&mut app, ShellCommand::Paste);
            let requests = app.take_os_requests();
            let [crate::app::OsRequest::ReadClipboard { id }] = requests.as_slice() else {
                panic!("the clipboard was not asked for: {requests:?}");
            };
            let opened = app.modal_gen;
            app.modal = None;
            (now.setup)(&mut app);
            // As if it were the same window: what is there tells the fields apart.
            app.modal_gen = opened;
            if app.current_paste_target() == wanted {
                same += 1;
                continue;
            }
            app.on_clipboard_paste(*id, LATE.to_owned());
            let there = leaked(&mut app);
            if !there.is_empty() {
                wrong.push((asked.label, at, now.label, there));
            }
        }
    }
    let secrets = |case: &Case| matches!(case.kind, TextKind::Secret { .. });
    assert_eq!(same, lines().filter(secrets).count(), "each is only itself");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Asks for the clipboard as the key bar's Paste does: the number of that request.
fn asks_for_the_clipboard(app: &mut App) -> u64 {
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    shell(app, ShellCommand::Paste);
    match app.take_os_requests().as_slice() {
        [crate::app::OsRequest::ReadClipboard { id }] => *id,
        requests => panic!("the clipboard was not asked for: {requests:?}"),
    }
}

/// The pages for a room and for a space have the same fields in the same places, and one gets
/// from one to the other without closing the window: what was asked for on one page goes into no
/// field of another.
#[test]
fn a_paste_that_comes_late_goes_into_no_other_page_of_its_window() {
    let pages = [
        Stage::Direct,
        Stage::Create,
        Stage::CreateSpace,
        Stage::Browse,
        Stage::Invite,
    ];
    for asked in pages {
        for now in pages {
            let (mut app, _commands) = demo();
            new_popup(&mut app, asked);
            let id = asks_for_the_clipboard(&mut app);
            let Some(Modal::New(popup)) = &mut app.modal else {
                panic!("the window is gone");
            };
            popup.stage = now;
            app.on_clipboard_paste(id, LATE.to_owned());
            let went_in = app.text_focus().is_some_and(|f| f.text().contains(LATE));
            assert_eq!(went_in, asked == now, "{asked:?}, then {now:?}");
            if asked != now {
                assert_eq!(leaked(&mut app), Vec::<&str>::new(), "{asked:?}, {now:?}");
                let said = crate::app::tests::toast_text(&app);
                assert_eq!(said, Some("Paste cancelled: another field is active"));
            }
        }
    }
}

/// A window of the same kind that takes the place of the one that asked is another window.
#[test]
fn a_paste_that_comes_late_goes_into_no_window_opened_since() {
    let (mut app, _commands) = demo();
    app.open_modal(Modal::New(Box::new(NewPopup::new(Stage::Create))));
    let id = asks_for_the_clipboard(&mut app);
    app.open_modal(Modal::New(Box::new(NewPopup::new(Stage::Create))));
    assert!(app.text_focus().is_some());
    app.on_clipboard_paste(id, LATE.to_owned());
    assert_eq!(leaked(&mut app), Vec::<&str>::new());
}
