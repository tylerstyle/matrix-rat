//! "Log out" in the settings: it says first what is lost for good, asks only where all of that
//! can be read, and stays under the finger that is to answer.
//!
//! The same question on the login screen is in `login.rs`.

use std::time::Duration;

use super::soon_after::SOON;
use super::{SIZES, Screen, from_palette, hears, inner_window, moderated, words_in_window};
use crate::app::App;
use crate::app::question::About;
use crate::app::voice::VoiceNote;
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{
    BackupStatus, DevicesCmd, DevicesEvent, MatrixCmd, MatrixEvent, OwnKeys, Queued,
    RecoveryStatus, Security, SyncTrouble,
};
use crate::modal::{Modal, Setting, SettingsMenu};
use crate::model::SendState;
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::HitId;
use crate::upload::Chosen;
use crate::verify::GUARD;

/// Whatever the question says is lost, with messages that are caught or not.
#[test]
fn a_second_tap_on_log_out_logs_out() {
    // The last ones: where the settings just about fit.
    let sizes = SIZES.into_iter().chain([(136, 10), (41, 58), (41, 64)]);
    for size in sizes {
        for unsent in [false, true] {
            for backup in [BackupStatus::Enabled, BackupStatus::Inactive] {
                for selected in [Setting::Profile, Setting::Sessions, Setting::Logout] {
                    log_out(size, unsent, backup, selected);
                }
            }
        }
    }
}

/// Two taps on "Log out" in the settings, opened at the row `selected`.
pub(super) fn log_out(size: (u16, u16), unsent: bool, backup: BackupStatus, selected: Setting) {
    let mut screen = Screen::new(size);
    let app = &mut screen.app;
    if unsent {
        let room = app.active;
        app.rooms[room].messages[0].state = SendState::Sending;
    }
    app.on_matrix(MatrixEvent::Security(Security {
        backup,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    let menu = SettingsMenu::select_on(selected, false, Platform::Browser);
    app.modal = Some(Modal::Settings(menu));
    screen.draw();
    let what = format!("{size:?}, unsent: {unsent}, {backup:?}, from {selected:?}");
    let question = screen.asks("logs out");
    let sent = screen.tap_twice("Log out", &question, |screen| {
        let sent = screen.sent();
        let [
            MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request }),
            MatrixCmd::AskQueued { .. },
        ] = sent.as_slice()
        else {
            panic!("{what}: {sent:?}");
        };
        let request = *request;
        let caught = true;
        let answer = DevicesEvent::CatchesAfterLogout { request, caught };
        screen.app.on_matrix(MatrixEvent::Devices(answer));
        screen.draw();
    });
    let Some(sent) = sent else {
        assert_ne!(selected, Setting::Logout, "{what}\n{}", screen.text());
        return;
    };
    assert!(
        matches!(sent.as_slice(), [MatrixCmd::Logout]),
        "{what}: {sent:?}\n{}",
        screen.text()
    );
}

/// What became of this device's own keys is told in a window that stays, and comes by itself.
/// While "Log out" asks, it waits: the question stands, and the next press answers it. Taken
/// back with Esc, the window comes once nothing else is open.
#[test]
fn news_of_this_devices_keys_waits_while_log_out_asks() {
    for size in SIZES {
        for found in [OwnKeys::SentAgain, OwnKeys::Lost] {
            let clock = GivenClock::start();
            let news = |own_keys| {
                MatrixEvent::Security(Security {
                    backup: BackupStatus::Enabled,
                    recovery: RecoveryStatus::Ready,
                    own_keys,
                    ..Security::default()
                })
            };
            let open = || {
                let mut screen = Screen::new(size);
                screen.app.on_matrix(news(OwnKeys::Gone));
                let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
                screen.app.modal = Some(Modal::Settings(menu));
                screen.draw();
                screen
            };
            let what = format!("{size:?}, {found:?}");

            let mut screen = open();
            let question = screen.asks("logs out");
            screen.tap(screen.find("Log out").unwrap());
            let sent = screen.sent();
            let [
                MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request }),
                MatrixCmd::AskQueued { .. },
            ] = sent.as_slice()
            else {
                panic!("{what}: {sent:?}");
            };
            let (request, caught) = (*request, true);
            let answer = DevicesEvent::CatchesAfterLogout { request, caught };
            screen.app.on_matrix(MatrixEvent::Devices(answer));
            screen.app.on_matrix(news(found));
            screen.app.tell_later_tick();
            screen.draw();
            assert_eq!(screen.app.window_asks(), Some(About::Logout), "{what}");
            assert!(
                screen.find(&question).is_some(),
                "{what}\n{}",
                screen.text()
            );
            // (The rows above can take fewer lines now.)
            screen.app.clicks_apart();
            screen.tap(screen.find("Log out").unwrap());
            let sent = screen.sent();
            assert!(
                matches!(sent.as_slice(), [MatrixCmd::Logout]),
                "{what}: {sent:?}\n{}",
                screen.text()
            );

            let mut screen = open();
            screen.tap(screen.find("Log out").unwrap());
            screen.app.on_matrix(news(found));
            screen.draw();
            assert_eq!(screen.app.window_asks(), Some(About::Logout), "{what}");
            for _ in 0..3 {
                if matches!(screen.app.modal, Some(Modal::Settings(_))) {
                    screen.key(KeyCode::Esc);
                }
            }
            assert!(screen.app.modal.is_none(), "{what}\n{}", screen.text());
            clock.pass(Duration::from_secs(10));
            screen.app.tell_later_tick();
            screen.draw();
            let text = match found {
                OwnKeys::Lost => crate::verify::KEYS_LOST,
                _ => crate::verify::KEYS_SENT_AGAIN,
            };
            assert!(
                matches!(&screen.app.modal, Some(Modal::Toast(note)) if note.text == text),
                "{what}\n{}",
                screen.text()
            );
        }
    }
}

/// Pressed on the last line of the list, with the account's name out of sight below it: the
/// question that would stand on that line is with the words then.
#[test]
fn log_out_asks_where_it_can_be_read_at_every_height() {
    let mut below = 0;
    for width in [36, 41, 45, 52, 60, 80] {
        for height in 8..=70 {
            let mut screen = Screen::new((width, height));
            let menu = SettingsMenu::select_on(Setting::Theme, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            let Some((column, row)) = screen.find("Log out") else {
                continue;
            };
            let target = screen.app.hits.at(column, row);
            below += usize::from(screen.app.hits.at(column, row + 1) != target);
            screen.tap((column, row));
            let question = screen.asks("logs out");
            assert_eq!(
                ui::question_words(&screen.app).as_deref(),
                Some(question.as_str())
            );
            let text = screen.text();
            let words: Vec<&str> = text
                .split([' ', '│', '"', '\n', '▲', '▼'])
                .filter(|word| !word.is_empty())
                .collect();
            let words = words.join(" ");
            assert!(words.contains(&question), "{width}x{height}\n{text}");
            // The way out stands behind it where one line has room for both. (Beside the label
            // there is less than below it, and below the list more than in the row.)
            let whole = words.contains(&format!("{question} · Esc stays"));
            let narrow = [36, 52, 60].contains(&width);
            assert!(whole || narrow, "{width}x{height}\n{text}");
            assert_eq!(
                whole,
                words.contains("· Esc stay"),
                "{width}x{height}\n{text}"
            );
        }
    }
    assert!(below > 0);
}

/// Where the settings have no line for the question, it is not asked, and a second tap does
/// not log out.
#[test]
fn log_out_does_not_ask_where_it_cannot_be_read() {
    // (Its row has all three rows there: none is left for what is lost.)
    let mut screen = with_losses((22, 8), true, Setting::Logout, LOSES[0]);
    let at = screen.find("Log out").unwrap();
    for _ in 0..3 {
        screen.tap(at);
        assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
        screen.app.clicks_apart();
    }
    let sent = screen.sent();
    assert!(!sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
    // With more room it is asked as anywhere.
    screen.resize((22, 23));
    let at = screen.find("Log out").unwrap();
    screen.tap(at);
    assert!(ui::question_words(&screen.app).is_some());
}

/// Tapped on a line of a long address, with "Log out" itself above the upper edge of a low
/// window: it asks on the lines of its row.
#[test]
fn log_out_asks_in_its_row_also_when_its_label_is_above_the_edge() {
    let mut asked = 0;
    for size in [(41, 8), (41, 9), (41, 12), (60, 8)] {
        for notches in 1..4 {
            let mut screen = Screen::new(size);
            screen.app.user_id = Some(format!("@{}:example.org", "alice-".repeat(20)));
            let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            for _ in 0..notches {
                screen.app.on_event(InputEvent::Scroll {
                    column: size.0 / 2,
                    row: 2,
                    lines: 1,
                });
                screen.draw();
            }
            if screen.find("Log out").is_some() {
                continue;
            }
            let Some(at) = screen.find("alice-") else {
                continue;
            };
            screen.tap(at);
            let what = format!("{size:?}, {notches} lines down\n{}", screen.text());
            if ui::question_words(&screen.app).is_none() {
                continue;
            }
            asked += 1;
            assert!(screen.find(&screen.asks("logs out")).is_some(), "{what}");
            let target = screen.app.hits.at(at.0, at.1);
            assert!(
                matches!(target, Some(HitId::Setting(..))),
                "{target:?}, {what}"
            );
        }
    }
    assert!(asked > 0);
}

/// The settings at "Log out" in a window of this size, with an address of this many times six
/// letters, scrolled down by so many lines. The logout would lose something, which takes lines
/// of its own.
fn at_log_out(size: (u16, u16), bar: bool, address: usize, down: usize) -> Screen {
    let mut screen = Screen::new(size);
    let room = screen.app.active;
    screen.app.rooms[room].messages[0].state = SendState::Sending;
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: BackupStatus::Inactive,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    screen.app.user_id = Some(format!("@{}:example.org", "alice-".repeat(address)));
    let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
    screen.app.modal = Some(Modal::Settings(menu));
    turn_to(&mut screen, size, bar);
    for _ in 0..down {
        screen.app.on_event(InputEvent::Scroll {
            column: size.0 / 2,
            row: 2,
            lines: 1,
        });
        screen.draw();
    }
    screen
}

/// All messages are sent, and the keys are backed up.
fn loses_nothing(screen: &mut Screen) {
    let room = screen.app.active;
    screen.app.rooms[room].messages[0].state = SendState::Sent;
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: BackupStatus::Enabled,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    assert_eq!(screen.app.logout_losses(), None);
    screen.draw();
}

/// Another size, with the key bar or without it, which takes rows of its own.
pub(super) fn turn_to(screen: &mut Screen, (width, height): (u16, u16), bar: bool) {
    screen.app.set_key_bar(bar);
    screen.terminal.backend_mut().resize(width, height);
    screen.app.on_event(InputEvent::Resize(width, height));
    screen.draw();
}

fn shows_a_setting(screen: &Screen) -> bool {
    let targets = screen.app.hits.entries();
    targets
        .iter()
        .any(|(_, target)| matches!(target, HitId::Setting(..)))
}

/// Tapped on a line of a long address, with its label above the edge; then the settings above
/// take more lines, and the whole row is below the window. The question is over, and what
/// there is of the settings is seen.
#[test]
fn log_out_asks_no_more_when_its_row_goes_out_of_sight() {
    let narrower: fn(&mut Screen, bool) = |screen, bar| turn_to(screen, (41, 8), bar);
    let trouble: fn(&mut Screen, bool) = |screen, _| {
        let trouble = SyncTrouble {
            why: "the server did not answer ".repeat(20),
            at: "12:34".into(),
            in_a_row: 3,
            reload: false,
            answered: false,
        };
        screen.app.on_matrix(MatrixEvent::SyncTrouble(trouble));
        screen.draw();
    };
    for (then, what) in [(narrower, "a narrower window"), (trouble, "a longer row")] {
        for bar in [false, true] {
            let mut screen = at_log_out((60, 8), bar, 40, 1);
            // (Its row has all lines of the window: there is none for what would be lost.)
            loses_nothing(&mut screen);
            assert!(screen.find("Log out").is_none(), "{}", screen.text());
            let at = screen.find("alice-").unwrap();
            screen.tap(at);
            assert!(ui::question_words(&screen.app).is_some());
            assert!(screen.find(&screen.asks("logs out")).is_some());
            then(&mut screen, bar);
            let what = format!("{what}, key bar: {bar}\n{}", screen.text());
            assert!(shows_a_setting(&screen), "{what}");
            assert_eq!(ui::question_words(&screen.app), None, "{what}");
            assert!(screen.find(&screen.asks("logs out")).is_none(), "{what}");
            // The next Enter only brings the row back.
            screen.app.clicks_apart();
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(!sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
            assert!(screen.find("› Log out").is_some(), "{}", screen.text());
        }
    }
}

/// From a window with room for all settings into a low one, and from a narrow one into one that
/// is wider and lower, where the address takes fewer lines.
#[test]
fn log_out_is_followed_with_its_question_into_a_lower_window() {
    for (address, before, after) in [
        (1, (80, 40), (80, 10)),
        (1, (80, 40), (80, 8)),
        (1, (80, 60), (80, 10)),
        (8, (22, 12), (26, 6)),
        (20, (22, 12), (26, 6)),
    ] {
        let mut screen = at_log_out(before, false, address, 0);
        screen.key(KeyCode::Enter);
        let what = format!("{before:?}\n{}", screen.text());
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        turn_to(&mut screen, after, false);
        let what = format!("{before:?}, then {after:?}\n{}", screen.text());
        assert!(screen.find("› Log out").is_some(), "{what}");
    }
}

/// However the settings are scrolled and wherever "Log out" was tapped: the question never
/// stands over all rows, and while it is open its first words are on the screen.
#[test]
fn the_question_of_log_out_leaves_a_row_in_every_window_that_changes() {
    const FIRST: [(u16, u16); 6] = [(60, 8), (41, 8), (41, 12), (22, 12), (80, 24), (36, 23)];
    const THEN: [(u16, u16); 7] = [
        (41, 8),
        (26, 6),
        (22, 8),
        (60, 8),
        (100, 8),
        (80, 9),
        (41, 23),
    ];
    let mut asked = 0;
    for before in FIRST {
        for after in THEN {
            for (address, down) in [(1, 0), (8, 1), (20, 0), (20, 2), (40, 1), (40, 4)] {
                for bar in [false, true] {
                    let mut screen = at_log_out(before, bar, address, down);
                    // The lowest line of its row that is on the screen.
                    let row = (0..before.1).rev().find_map(|y| {
                        let at = (before.0 / 2, y);
                        let target = screen.app.hits.at(at.0, at.1);
                        matches!(target, Some(HitId::Setting(..))).then_some(at)
                    });
                    let Some(at) = row else {
                        continue;
                    };
                    screen.tap(at);
                    asked += usize::from(ui::question_words(&screen.app).is_some());
                    for size in [after, before] {
                        turn_to(&mut screen, size, bar);
                        if screen.app.hits.last_rect_of(HitId::PopupEscape).is_none() {
                            // Too low for the settings.
                            continue;
                        }
                        let what = format!(
                            "{before:?}, then {size:?}, address {address}, {down} down, \
                             key bar: {bar}\n{}",
                            screen.text()
                        );
                        assert!(shows_a_setting(&screen), "{what}");
                        if let Some(words) = ui::question_words(&screen.app) {
                            let (first, _) = words.split_once(" logs").unwrap();
                            assert!(screen.find(first).is_some(), "{what}");
                        }
                    }
                }
            }
        }
    }
    assert!(asked >= 200, "{asked}");
}

/// Asked in a wide window, which then gets narrow and low (a phone is turned, its keyboard
/// comes up): the settings above take more lines now, and "Log out" is in sight with its
/// question all the same. Where the question has no room, it is over.
#[test]
fn log_out_stays_in_sight_with_its_question_when_the_window_gets_low() {
    let mut asked = 0;
    for before in [(88, 12), (100, 14), (80, 24), (60, 20), (41, 40)] {
        for after in [
            (41, 8),
            (41, 9),
            (41, 12),
            (36, 8),
            (36, 23),
            (22, 8),
            (80, 9),
        ] {
            let mut screen = Screen::new(before);
            let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            screen.key(KeyCode::Enter);
            let question = screen.asks("logs out");
            assert!(screen.find(&question).is_some(), "{}", screen.text());
            screen.resize(after);
            let what = format!("{before:?}, then {after:?}\n{}", screen.text());
            let row = screen.find("› Log out");
            assert!(row.is_some(), "{what}");
            let Some(words) = ui::question_words(&screen.app) else {
                continue;
            };
            asked += 1;
            assert!(words_in_window(&screen).contains(&words), "{what}");
            screen.sent();
            screen.app.clicks_apart();
            screen.tap(row.unwrap());
            let sent = screen.sent();
            assert!(matches!(sent.as_slice(), [MatrixCmd::Logout]), "{what}");
        }
    }
    assert!(asked >= 25, "{asked}");
}

/// What a logout loses: messages that wait to be sent, two files and a voice message in the
/// message box, drafts, saved messages, the keys without a backup, and the stores of earlier logins.
#[derive(Clone, Copy, Debug)]
pub(super) struct Loses {
    unsent: Queued,
    in_the_box: bool,
    drafts: usize,
    saved: usize,
    keys: bool,
    stores: usize,
}

pub(super) const LOSES: [Loses; 15] = {
    let nothing = Loses {
        unsent: Queued::Nothing,
        in_the_box: false,
        drafts: 0,
        saved: 0,
        keys: false,
        stores: 0,
    };
    [
        Loses {
            unsent: Queued::Something(0),
            ..nothing
        },
        Loses {
            keys: true,
            ..nothing
        },
        Loses {
            stores: 1,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(0),
            keys: true,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(0),
            keys: true,
            stores: 2,
            ..nothing
        },
        Loses {
            unsent: Queued::Unknown,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(12),
            ..nothing
        },
        Loses {
            unsent: Queued::Unknown,
            keys: true,
            stores: 2,
            ..nothing
        },
        Loses {
            drafts: 12,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(12),
            in_the_box: false,
            drafts: 12,
            saved: 0,
            keys: true,
            stores: 2,
        },
        Loses {
            unsent: Queued::Unknown,
            in_the_box: false,
            drafts: 2,
            saved: 0,
            keys: true,
            stores: 2,
        },
        Loses {
            in_the_box: true,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(12),
            in_the_box: true,
            drafts: 12,
            saved: 0,
            keys: true,
            stores: 2,
        },
        Loses {
            saved: 12,
            ..nothing
        },
        Loses {
            unsent: Queued::Unknown,
            in_the_box: true,
            drafts: 12,
            saved: 123,
            keys: true,
            stores: 12,
        },
    ]
};

/// Two files wait in the message box of the open room, and a voice message recorded there.
fn fills_the_box(app: &mut App) {
    let scope = app.attach_scope().unwrap();
    let file = Chosen {
        source: std::path::PathBuf::from("/rat.png").into(),
        name: "rat.png".to_owned(),
        size: 1,
    };
    app.attach.pending.insert(scope.clone(), vec![file; 2]);
    let voice = VoiceNote::from_bytes(b"OggS".to_vec(), Duration::from_secs(3), vec![1]);
    app.attach.add_voice(scope, voice, 4);
}

/// So many messages are saved, and no others.
fn saves(app: &mut App, count: usize) {
    app.bookmarks.store = crate::saved::SavedStore::default();
    for n in 0..count {
        let item = crate::saved::SavedItem {
            room_id: "!saved:example.org".to_owned(),
            event_id: format!("$saved{n}"),
            thread: None,
            saved_at: 1_700_000_000,
            remind_at: None,
            done: false,
        };
        assert!(app.bookmarks.store.add(item).is_ok());
    }
}

/// The settings at `setting` in a window of this size, for an account that has all that to lose.
pub(super) fn with_losses(size: (u16, u16), bar: bool, setting: Setting, loses: Loses) -> Screen {
    let mut screen = Screen::new(size);
    match loses.unsent {
        // (The app sees it in the open room, and nobody has counted.)
        Queued::Something(0) => {
            let room = screen.app.active;
            screen.app.rooms[room].messages[0].state = SendState::Sending;
            if loses.drafts > 0 {
                hears(&mut screen.app, Queued::Nothing, loses.drafts);
            }
        }
        queued => hears(&mut screen.app, queued, loses.drafts),
    }
    if loses.in_the_box {
        fills_the_box(&mut screen.app);
    }
    saves(&mut screen.app, loses.saved);
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: match loses.keys {
            true => BackupStatus::Inactive,
            false => BackupStatus::Enabled,
        },
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    screen
        .app
        .on_matrix(MatrixEvent::EarlierStores(loses.stores));
    let menu = SettingsMenu::select_on(setting, false, Platform::Browser);
    screen.app.modal = Some(Modal::Settings(menu));
    turn_to(&mut screen, size, bar);
    screen.sent();
    screen
}

/// The question before a logout stands in the window, with what is lost: in full or in short,
/// which is returned. Nothing covers a part of it.
fn reads_all_that_is_lost(screen: &Screen, what: &str) -> bool {
    let words = words_in_window(screen);
    let question = screen.asks("logs out");
    assert!(words.contains(&question), "{what}");
    let whole = words.contains(&format!("{question} · Esc stays"));
    assert_eq!(whole, words.contains("· Esc"), "{what}");
    let in_full = words.contains(&screen.app.logout_losses().unwrap());
    let short = screen.app.logout_losses_in_short().unwrap();
    assert_ne!(in_full, words.contains(&short), "{what}");
    in_full
}

/// How many rows the settings have for a question before the logout and what is lost, where all
/// other rows give way, and how many they need: in full, and in short.
fn rows_for_losses(screen: &Screen) -> (usize, [usize; 2]) {
    let Some(window) = inner_window(screen) else {
        return (0, [1, 1]);
    };
    let is_its = |y: &u16| match screen.app.hits.at(window.x, *y) {
        Some(HitId::Setting(index, _)) => Setting::ALL[index] == Setting::Logout,
        _ => false,
    };
    let others = (window.top()..window.bottom()).filter(|y| !is_its(y));
    let rows = |text: &str| crate::text::wrap_at_spaces(text, usize::from(window.width)).len();
    // The question itself is in its row, or needs rows, too.
    let question = screen.asks("logs out");
    let in_row = screen.find(&question[..9]).is_some_and(|(_, y)| is_its(&y));
    let whole = format!("{question} · Esc stays");
    let question = match in_row {
        true => 0,
        false if crate::text::width(&whole) <= usize::from(window.width) => 1,
        false => rows(&question),
    };
    let app = &screen.app;
    let losses = [app.logout_losses(), app.logout_losses_in_short()];
    let needed = losses.map(|losses| question + rows(&losses.unwrap()));
    (others.count(), needed)
}

/// A yes counts only to what can be read, all of it. And no frame says that the next press logs
/// out where it does not. It asks wherever there is room, in full if there is room for that.
#[test]
fn log_out_asks_only_where_all_that_is_lost_can_be_read() {
    let mut asked = [0; LOSES.len()];
    for (width, height) in [22, 30, 41, 60, 80, 100]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)))
    {
        for (at, loses) in LOSES.into_iter().enumerate() {
            for bar in [false, true] {
                let mut screen = with_losses((width, height), bar, Setting::Logout, loses);
                screen.key(KeyCode::Enter);
                let what = format!(
                    "{width}x{height}, key bar: {bar}, {loses:?}\n{}",
                    screen.text()
                );
                let asks = ui::question_words(&screen.app).is_some();
                let (rows, [in_full, in_short]) = rows_for_losses(&screen);
                if asks {
                    asked[at] += 1;
                    let reads_in_full = reads_all_that_is_lost(&screen, &what);
                    assert_eq!(reads_in_full, in_full <= rows, "{what}");
                } else {
                    let words = words_in_window(&screen);
                    assert!(!words.contains("logs out"), "{what}");
                    assert!(in_short > rows, "{what}");
                }
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                let logs_out = sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout));
                assert_eq!(logs_out, asks, "{what}");
            }
        }
    }
    assert!(asked.iter().all(|asked| *asked >= 80), "{asked:?}");
}

/// "Log out", highlighted for Enter or `tapped` at the end of the settings, asks with all that is
/// lost, and logs out.
fn asks_and_logs_out(size: (u16, u16), bar: bool, loses: Loses, tapped: bool) {
    let mut screen = match tapped {
        true => scrolled_to_log_out(size, bar, loses),
        false => with_losses(size, bar, Setting::Logout, loses),
    };
    let at = screen.find("Log out");
    let press = |screen: &mut Screen| match tapped {
        true => screen.tap(at.unwrap()),
        false => screen.key(KeyCode::Enter),
    };
    press(&mut screen);
    let what = format!("{size:?}, {loses:?}, tapped: {tapped}\n{}", screen.text());
    assert!(ui::question_words(&screen.app).is_some(), "{what}");
    match screen.app.logout_losses() {
        Some(_) => drop(reads_all_that_is_lost(&screen, &what)),
        None => assert!(
            words_in_window(&screen).contains(&screen.asks("logs out")),
            "{what}"
        ),
    }
    screen.sent();
    screen.app.clicks_apart();
    press(&mut screen);
    let sent = screen.sent();
    let logs_out = sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout));
    assert!(logs_out, "{what}");
}

/// The question on the uppermost row, beside the label, and more rows above that: the mark for
/// them stands beside the question.
#[test]
fn the_mark_for_more_settings_covers_no_word_of_the_question() {
    let mut seen = 0;
    for (width, height) in (56..=64).flat_map(|width| (8..=16).map(move |height| (width, height))) {
        for loses in LOSES {
            for bar in [false, true] {
                let mut screen = with_losses((width, height), bar, Setting::Logout, loses);
                screen.key(KeyCode::Enter);
                let what = format!("{width}x{height}\n{}", screen.text());
                let Some(window) = inner_window(&screen) else {
                    continue;
                };
                let buffer = screen.terminal.backend().buffer();
                let mark = buffer[(window.right() - 1, window.y)].symbol();
                let row = screen.find("› Log out").unwrap().1;
                if ui::question_words(&screen.app).is_some() && row == window.y && mark == "▲" {
                    seen += 1;
                    reads_all_that_is_lost(&screen, &what);
                }
            }
        }
    }
    assert!(seen > 0);
}

/// A phone with its keyboard open, held sideways and upright: whatever is lost.
#[test]
fn log_out_can_be_answered_over_a_phones_keyboard_whatever_is_lost() {
    for size in [(100, 8), (100, 14), (41, 12)] {
        for tapped in [false, true] {
            let old = (0..3).flat_map(|n| [(n, 0), (n, 1), (n, 12)]);
            for ((stores, drafts), in_the_box) in old.flat_map(|n| [(n, false), (n, true)]) {
                for (unsent, keys) in [
                    Queued::Nothing,
                    Queued::Something(0),
                    Queued::Something(12),
                    Queued::Unknown,
                ]
                .into_iter()
                .flat_map(|unsent| [(unsent, false), (unsent, true)])
                {
                    for saved in [0, 12] {
                        let loses = Loses {
                            unsent,
                            in_the_box,
                            drafts,
                            saved,
                            keys,
                            stores,
                        };
                        asks_and_logs_out(size, true, loses, tapped);
                    }
                }
            }
        }
    }
}

/// Where the settings have three rows on such a phone, "Log out" has two of them. There is one
/// for the question and one for what is lost, if that is one thing.
#[test]
fn log_out_can_be_answered_in_three_rows_where_one_thing_is_lost() {
    let nothing = Loses {
        unsent: Queued::Nothing,
        in_the_box: false,
        drafts: 0,
        saved: 0,
        keys: false,
        stores: 0,
    };
    let one_thing = [0, 1, 2, 5, 6, 8, 13].map(|at| LOSES[at]);
    for loses in [nothing].into_iter().chain(one_thing) {
        for width in [34, 36, 38, 40, 41] {
            for height in [8, 11, 13, 14, 15] {
                for tapped in [false, true] {
                    asks_and_logs_out((width, height), true, loses, tapped);
                }
            }
        }
    }
}

#[test]
fn what_a_logout_loses_is_said_in_few_words_too() {
    let words_with = |unsent, in_the_box, drafts, keys, stores| {
        let loses = Loses {
            unsent,
            in_the_box,
            drafts,
            saved: 0,
            keys,
            stores,
        };
        let screen = with_losses((80, 24), false, Setting::Logout, loses);
        screen.app.logout_losses_in_short()
    };
    let words = |unsent, keys, stores| words_with(unsent, false, 0, keys, stores);
    // All that would have been sent is one number.
    let and_the_box = |unsent, drafts| words_with(unsent, true, drafts, false, 0);
    let (none, some) = (Queued::Nothing, Queued::Something(0));
    assert_eq!(words(none, false, 0), None);
    for (loses, says) in [
        (words(some, false, 0), "Lost: unsent messages"),
        (words(none, true, 0), "Lost: keys (no backup)"),
        (words(none, false, 1), "Lost: 1 old store"),
        (
            words(some, true, 0),
            "Lost: unsent messages, keys (no backup)",
        ),
        (
            words(Queued::Something(3), true, 2),
            "Lost: 3 unsent messages, keys (no backup), 2 old stores",
        ),
        (
            words(Queued::Unknown, true, 2),
            "Lost: maybe unsent messages, keys (no backup), 2 old stores",
        ),
        (and_the_box(none, 0), "Lost: 3 unsent messages"),
        (and_the_box(some, 0), "Lost: unsent messages"),
        (
            and_the_box(Queued::Something(12), 0),
            "Lost: 15 unsent messages",
        ),
        (and_the_box(Queued::Unknown, 0), "Lost: 3+ unsent messages"),
        (and_the_box(none, 1), "Lost: 3 unsent, 1 draft"),
        (and_the_box(some, 1), "Lost: some unsent, 1 draft"),
        (and_the_box(Queued::Unknown, 1), "Lost: 3+ unsent, 1 draft"),
    ] {
        assert_eq!(loses.as_deref(), Some(says));
    }
}

/// The settings at their end, with the rows as they are for another setting.
fn scrolled_to_log_out(size: (u16, u16), bar: bool, loses: Loses) -> Screen {
    let mut screen = with_losses(size, bar, Setting::Theme, loses);
    for _ in 0..80 {
        screen.app.on_event(InputEvent::Scroll {
            column: size.0 / 2,
            row: 2,
            lines: 1,
        });
        screen.draw();
    }
    screen
}

/// A tap on "Log out" asks wherever Enter on it does. The row keeps its place under the finger
/// if the question has room there. Where it has to move, nothing else is hit at its old place.
#[test]
fn log_out_asks_by_a_tap_wherever_it_asks_by_enter() {
    let (mut asked, mut moved, mut covered) = (0, 0, 0);
    for (width, height) in [22, 30, 35, 37, 41, 60, 80]
        .into_iter()
        .flat_map(|width| (6..=16).map(move |height| (width, height)))
    {
        for loses in LOSES {
            for bar in [false, true] {
                let mut entered = with_losses((width, height), bar, Setting::Logout, loses);
                entered.key(KeyCode::Enter);
                let mut tapped = scrolled_to_log_out((width, height), bar, loses);
                let Some(at) = tapped.find("Log out") else {
                    continue;
                };
                tapped.tap(at);
                let what = format!("{width}x{height}, {bar}, {loses:?}\n{}", tapped.text());
                let asks = ui::question_words(&tapped.app).is_some();
                let enter_asks = ui::question_words(&entered.app).is_some();
                assert_eq!(asks, enter_asks, "{what}");
                if !asks {
                    continue;
                }
                asked += 1;
                reads_all_that_is_lost(&tapped, &what);
                if tapped.find("Log out") != Some(at) {
                    moved += 1;
                    covered += usize::from(tap_where_log_out_was(&mut tapped, at, &what));
                }
            }
        }
    }
    let what = format!("{asked}, {moved} moved, {covered} of them away");
    assert!(asked >= 300 && moved < asked / 4 && covered > 0, "{what}");
}

/// The question has room in the row, which stays, and another tap there answers it.
#[test]
fn log_out_stays_under_the_finger_where_its_question_has_room() {
    for (size, bar) in [((35, 10), false), ((37, 11), false)] {
        let mut screen = scrolled_to_log_out(size, bar, LOSES[3]);
        let at = screen.find("Log out").unwrap();
        screen.tap(at);
        let what = format!("{size:?}\n{}", screen.text());
        assert_eq!(screen.find("Log out"), Some(at), "{what}");
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        reads_all_that_is_lost(&screen, &what);
        screen.sent();
        screen.app.clicks_apart();
        screen.tap(at);
        assert!(logs_out(&screen.sent()), "{what}");
    }
}

/// Where the row had to move for the question, words stand at its old place, or a line of the
/// row does. Another tap there does nothing, or answers.
fn tap_where_log_out_was(screen: &mut Screen, before: (u16, u16), what: &str) -> bool {
    let after = screen.find("Log out").unwrap();
    let its = screen.app.hits.at(after.0, after.1);
    let there = screen.app.hits.at(before.0, before.1);
    if there == its {
        return false;
    }
    assert_eq!(there, Some(HitId::Overlay), "{what}");
    screen.sent();
    let text = screen.text();
    for _ in 0..2 {
        screen.app.clicks_apart();
        screen.tap(before);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
        assert_eq!(screen.text(), text);
    }
    // The question is still there, and the row answers it.
    screen.app.clicks_apart();
    screen.tap(after);
    assert!(logs_out(&screen.sent()), "{what}");
    true
}

pub(super) fn logs_out(sent: &[MatrixCmd]) -> bool {
    sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout))
}

/// In a window of another size what is lost may stand there in short, or in full again: it is
/// the same, so the answer to it counts at once.
#[test]
fn what_a_logout_loses_is_no_news_in_fewer_words() {
    let (large, low) = ((100, 40), (100, 8));
    // (One loss alone has room in both.)
    let several = LOSES[3..].iter().filter(|loses| loses.keys);
    for (before, after) in [(large, low), (low, large)] {
        for loses in several.clone() {
            let mut screen = with_losses(before, true, Setting::Logout, *loses);
            screen.key(KeyCode::Enter);
            let in_full = reads_all_that_is_lost(&screen, &screen.text());
            assert_eq!(in_full, before == large, "{}", screen.text());
            turn_to(&mut screen, after, true);
            let in_full = reads_all_that_is_lost(&screen, &screen.text());
            assert_eq!(in_full, after == large, "{}", screen.text());
            screen.sent();
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
        }
    }
}

/// "Log out" in the palette, and Enter, Enter, Enter without looking: the settings open, they
/// ask, and that is all.
#[test]
fn three_quick_enters_on_log_out_only_ask() {
    let clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    from_palette(&mut screen, "Log out");
    let asks = |screen: &Screen| screen.app.window_asks() == Some(About::Logout);
    let out = |sent: &[MatrixCmd]| sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout));
    assert!(!asks(&screen), "{}", screen.text());
    for _ in 0..2 {
        clock.pass(SOON);
        screen.key(KeyCode::Enter);
        assert!(asks(&screen), "{}", screen.text());
    }
    let sent = screen.sent();
    assert!(!out(&sent), "{sent:?}");
    clock.pass(GUARD);
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(out(&sent), "{sent:?}");
}
