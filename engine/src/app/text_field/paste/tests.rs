use crate::action::Pane;
use crate::app::App;
use crate::app::text_field::TextKind;
use crate::app::text_field::tests::cases::{Case, RECOVERY, cases};
use crate::app::text_field::tests::{demo, draw_at, press, shell};
use crate::devices::KeysStage;
use crate::input::{InputEvent, ShellCommand};
use crate::lineedit::LineEdit;
use crate::modal::Modal;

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
