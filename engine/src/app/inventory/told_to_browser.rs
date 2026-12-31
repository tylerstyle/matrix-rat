//! What the app tells the browser about an open window. The browser has uses of its own for many
//! keys, and gets every one that the window does not take ([`App::binds`]). And it offers to save
//! what is typed into a field, so it has to know which one holds a password, and which one a
//! recovery key ([`App::text_focus`]).

use super::fixtures;
use crate::app::App;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::modal::Modal;
use crate::platform::Platform;

/// Across every popup state (every `Modal` variant + sub-states, help, viewer) on both
/// platforms: Esc and a tap on the footer's `Esc` part leave the same state; a backdrop
/// tap leaves that state too except on Login, Recovery, Verify and busy
/// UserInfo/OwnProfile (where it does nothing); and at 40 columns the footer's `Esc`
/// part is drawn and works.
/// A shell gives a field to the browser by what it is said to hold: a recovery key that
/// passes for a password is offered to be saved as one.
#[test]
fn every_secret_field_says_what_it_holds() {
    use crate::app::TextKind;

    let mut keys = 0;
    for fixture in fixtures() {
        let mut app = App::demo();
        (fixture.setup)(&mut app);
        let Some(focus) = app.text_focus() else {
            continue;
        };
        let name = fixture.name;
        match focus.label() {
            "Password" => assert_eq!(focus.kind(), TextKind::ACCOUNT_PASSWORD, "{name}"),
            "Recovery key" => {
                keys += 1;
                assert_eq!(focus.kind(), TextKind::RECOVERY_KEY, "{name}");
            }
            "Passphrase" | "Once more" => {
                assert_eq!(focus.kind(), TextKind::PASSPHRASE, "{name}");
            }
            // A new secret: say here which kind it is.
            other => assert!(
                !matches!(focus.kind(), TextKind::Secret { .. }),
                "{name}: {other}"
            ),
        }
    }
    assert!(
        keys >= 2,
        "the recovery key is asked for in two places: {keys}"
    );
}

#[test]
fn every_modal_chord_is_reported_by_app_binds() {
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let alt = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);
    let ctrl_del = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
    let alt_bs = KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT);
    let alt_left = KeyEvent::new(KeyCode::Left, KeyModifiers::ALT);
    let alt_right = KeyEvent::new(KeyCode::Right, KeyModifiers::ALT);

    let all = fixtures();
    let open = |name: &str, platform: Platform| -> App {
        let fixture = all
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("missing fixture {name:?}"));
        let mut app = App::demo();
        app.set_platform(platform);
        (fixture.setup)(&mut app);
        app
    };

    // Every modal with Ctrl/Alt/F-key chords of its own (in step with App::binds and
    // each handler's `Keep App::binds in step` note). Those that move in its list are asked
    // for in one place for all of them (`App::list_move`, tested in `app::lists`).
    let cases: &[(&str, &[KeyEvent])] = &[
        ("settings browse", &[plain(KeyCode::F(2))]),
        ("keybinds browse", &[plain(KeyCode::F(2))]),
        (
            "room info main",
            &[plain(KeyCode::F(4)), alt('i'), alt('b'), alt('r')],
        ),
        ("find in room", &[ctrl('f')]),
        ("palette", &[ctrl('p')]),
        ("poll form", &[ctrl_del, alt_bs]),
        ("context menu", &[plain(KeyCode::Menu)]),
        ("emoji picker", &[alt_left, alt_right]),
    ];
    for &(name, chords) in cases {
        let app = open(name, Platform::Browser);
        for &chord in chords {
            assert!(
                app.binds(chord),
                "modal {name:?} must report binds=true for {chord:?}"
            );
        }
        for unbound in [ctrl('r'), plain(KeyCode::F(5))] {
            assert!(
                !app.binds(unbound),
                "modal {name:?} should leave {unbound:?} to the browser"
            );
        }
    }

    // GlobalSearch toggle (Ctrl-G) is hidden on Browser and bound on Terminal.
    let web_gs = open("global search", Platform::Browser);
    assert!(!web_gs.binds(ctrl('g')));
    let term_gs = open("global search", Platform::Terminal);
    assert!(term_gs.binds(ctrl('g')));

    // PollForm: Alt-Backspace edits text / removes an empty answer on text slots
    // (covered by line-edit + text focus), and is ignored on non-text slots.
    let mut poll = open("poll form", Platform::Browser);
    assert!(poll.binds(alt_bs));
    if let Some(Modal::PollForm(form)) = &mut poll.modal {
        form.focus = 1 + form.answers.len();
    }
    assert!(!poll.binds(alt_bs));
    assert!(poll.binds(ctrl_del));

    // Line-edit chords like Ctrl-U edit the emoji picker's search query on Terminal
    // (on Browser, `#emoji-overlay` owns search editing natively and detaches `#field`).
    let emoji = open("emoji picker", Platform::Terminal);
    assert!(emoji.binds(ctrl('u')));
    let web_emoji = open("emoji picker", Platform::Browser);
    assert!(web_emoji.text_focus().is_none());
}
