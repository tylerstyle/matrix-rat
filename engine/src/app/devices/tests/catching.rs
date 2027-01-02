//! Catching messages while logged out, in the key backup popup.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    RECOVERY_KEY, arm, backed, click, connected, devices, done, find, key, on_status, present,
    recovery, screen, security, sent_recovery, shown_key, toast, type_text, with_recovery,
    without_recovery,
};
use crate::action::Action;
use crate::app::App;
use crate::catching::{CatchForm, CatchStep};
use crate::config::Config;
use crate::devices::{Click, KeysStage};
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{
    BackupStatus, BackupUpload, CatchCmd, CatchOutcome, Catching, DeviceTrust, DevicesCmd,
    DevicesEvent, Fetching, MatrixCmd, MatrixEvent, RecoveryKey, RecoveryOutcome, RecoveryStatus,
    SyncStatus,
};
use crate::modal::{Modal, Setting};
use crate::platform::Platform;
use crate::ui::hit::HitId;

fn on(stored: bool, key: bool, current: bool, unfinished: bool) -> Catching {
    Catching::On {
        stored,
        key,
        current,
        unfinished,
    }
}

const FINE: Catching = Catching::On {
    stored: true,
    key: true,
    current: true,
    unfinished: false,
};

/// The title of the popup's first page.
const STATUS: &str = "Key backup and recovery";

fn state(app: &App, state: Catching) -> MatrixEvent {
    devices(DevicesEvent::Catching {
        watch: app.devices.watch.unwrap_or(0),
        state,
    })
}

fn answered(request: u64, outcome: CatchOutcome) -> MatrixEvent {
    devices(DevicesEvent::Catch { request, outcome })
}

fn fetching(news: Fetching) -> MatrixEvent {
    devices(DevicesEvent::Fetching(news))
}

/// The key backup popup, open on a verified device with recovery, the server having said
/// `catching`; on the smallest screen popups are made for.
fn popup(catching: Catching) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, _, mut commands) = connected();
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_matrix(backed(&app, present(12), BackupUpload::Idle));
    app.on_matrix(state(&app, catching));
    super::drain(&mut commands);
    (
        app,
        Terminal::new(TestBackend::new(80, 24)).unwrap(),
        commands,
    )
}

fn form(app: &mut App) -> &mut CatchForm {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Catch(form) => form,
            other => panic!("not on a page of it: {other:?}"),
        },
        other => panic!("no key backup popup: {other:?}"),
    }
}

/// The text of the popup titled `title` as it reads, however it was broken into lines.
fn words(app: &mut App, terminal: &mut Terminal<TestBackend>, title: &str) -> String {
    let text = screen(app, terminal);
    let (left, top) = find(&text, &format!("╭ {title}"));
    let buffer = terminal.backend().buffer();
    // (What `find` counts starts with a quotation mark.)
    let from = left;
    let right = (from..buffer.area.right())
        .find(|x| buffer[(*x, top)].symbol() == "╮")
        .unwrap();
    let mut words = String::new();
    for y in top + 1..buffer.area.bottom() {
        if buffer[(right, y)].symbol() == "╯" {
            break;
        }
        for x in from..right {
            words.push_str(buffer[(x, y)].symbol());
        }
        words.push(' ');
    }
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The guard time is over (rather than waited for).
fn armed(app: &mut App) {
    form(app).armed_at = None;
}

/// The one command that was sent, with its request.
fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Option<(u64, CatchCmd)> {
    super::drain(commands)
        .into_iter()
        .find_map(|command| match command {
            MatrixCmd::Devices(DevicesCmd::Catch { request, command }) => Some((request, command)),
            _ => None,
        })
}

#[test]
fn it_is_turned_on_with_the_recovery_key_which_is_not_kept() {
    let (mut app, mut terminal, mut commands) = popup(Catching::Off);
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("catch_status_off", text);
    let (col, row) = find(&text, " Catch messages: off… ");
    app.on_event(click(col + 1, row));
    insta::assert_snapshot!("catch_turn_on", screen(&mut app, &mut terminal));
    // Nothing typed: nothing sent.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_none());
    app.on_event(InputEvent::Paste(format!(" {RECOVERY_KEY} ")));
    app.on_event(key(KeyCode::Enter));
    let (request, command) = sent(&mut commands).expect("asked for");
    match command {
        CatchCmd::On { key, may_lose } => {
            assert_eq!(key.as_str(), RECOVERY_KEY);
            assert!(!may_lose);
        }
        other => panic!("{other:?}"),
    }
    assert!(form(&mut app).field().is_none());
    assert!(!format!("{app:?}").contains(RECOVERY_KEY));
    find(&screen(&mut app, &mut terminal), "Asking your homeserver…");
    // Another request of the same kind waits for the first.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_none());
    app.on_matrix(answered(request, CatchOutcome::On));
    assert!(on_status(&app));
    assert!(toast(&app).starts_with("On: "), "{}", toast(&app));
    app.on_matrix(state(&app, FINE));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("catch_status_on", text);
}

#[test]
fn a_wrong_recovery_key_is_said_and_can_be_typed_again() {
    let (mut app, mut terminal, mut commands) = popup(Catching::Off);
    app.on_event(key(KeyCode::Char('c')));
    type_text(&mut app, "EsTx nope");
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent(&mut commands).expect("asked for");
    app.on_matrix(answered(request, CatchOutcome::WrongKey));
    let text = screen(&mut app, &mut terminal);
    find(&text, "That is not your recovery key. Nothing was changed.");
    // Drawing it does not take the word away; typing does.
    find(
        &screen(&mut app, &mut terminal),
        "That is not your recovery key",
    );
    type_text(&mut app, "EsTx");
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("That is not your"), "{text}");
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent(&mut commands).expect("tried again");
    app.on_matrix(answered(request, CatchOutcome::Failed("It broke.".into())));
    find(&screen(&mut app, &mut terminal), "It broke.");
    app.on_event(key(KeyCode::Esc));
    assert!(on_status(&app));
}

#[test]
fn the_switch_is_greyed_with_the_reason() {
    // A server that has no such thing: said on the page and on trying, nothing is sent.
    let (mut app, mut terminal, mut commands) = popup(Catching::Unsupported);
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("catch_status_unsupported", text);
    app.on_event(key(KeyCode::Char('c')));
    assert!(on_status(&app));
    assert!(toast(&app).contains("MSC3814"), "{}", toast(&app));
    assert!(sent(&mut commands).is_none());
    assert_eq!(
        app.palette_context().catch_refused,
        Some("your homeserver does not support it")
    );
    // What this device lacks.
    let off = |device, recovery| {
        let (mut app, terminal, commands) = popup(Catching::Off);
        app.on_matrix(MatrixEvent::Security(security(
            device,
            BackupStatus::Inactive,
            recovery,
        )));
        (app, terminal, commands)
    };
    let cases = [
        (
            DeviceTrust::Verified,
            RecoveryStatus::NotSetUp,
            "set up recovery first",
        ),
        (
            DeviceTrust::Unverified,
            RecoveryStatus::NeedsKey,
            "enter your recovery key first",
        ),
        (
            DeviceTrust::Unverified,
            RecoveryStatus::Ready,
            "this device is not verified",
        ),
    ];
    for (device, recovery, why) in cases {
        let (mut app, _, mut commands) = off(device, recovery);
        assert_eq!(app.palette_context().catch_refused, Some(why));
        let mut wide = Terminal::new(TestBackend::new(100, 40)).unwrap();
        let said = words(&mut app, &mut wide, STATUS);
        assert!(said.contains(why), "{said}");
        app.on_event(key(KeyCode::Char('c')));
        assert!(on_status(&app), "{why}");
        assert!(!toast(&app).is_empty());
        assert!(sent(&mut commands).is_none());
    }
    let (mut app, _, _commands) = off(DeviceTrust::Verified, RecoveryStatus::Ready);
    let mut without_keys = security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    );
    without_keys.signing_keys = false;
    app.on_matrix(MatrixEvent::Security(without_keys));
    assert_eq!(
        app.palette_context().catch_refused,
        Some("this device lacks signing keys")
    );
    // While a recovery key is being made.
    let (mut app, _, _commands) = popup(Catching::Off);
    app.devices.recovery_request = Some(99);
    assert_eq!(app.palette_context().catch_refused, Some("under way"));
}

/// Where it is on and something is wrong, the page says what, and has the button for it.
#[test]
fn what_is_wrong_is_said_with_a_way_to_put_it_right() {
    // The stored device is gone, and the key is here.
    let (mut app, mut terminal, mut commands) = popup(on(false, true, true, false));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Catch messages: on…");
    let said = words(&mut app, &mut terminal, STATUS);
    assert!(said.contains("nothing is caught now"), "{said}");
    app.on_event(key(KeyCode::Char('c')));
    insta::assert_snapshot!("catch_missing", screen(&mut app, &mut terminal));
    app.on_event(key(KeyCode::Enter));
    let (request, command) = sent(&mut commands).expect("tried again");
    assert!(matches!(command, CatchCmd::Again), "{command:?}");
    app.on_matrix(answered(request, CatchOutcome::On));
    assert!(on_status(&app));
    // Not emptied to its end.
    let (mut app, mut terminal, mut commands) = popup(on(true, true, true, true));
    app.on_event(key(KeyCode::Char('c')));
    let said = words(&mut app, &mut terminal, "Catch messages");
    assert!(said.contains("tried again by itself"), "{said}");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(sent(&mut commands), Some((_, CatchCmd::Again))));
    // No key here, or a secret under an earlier recovery key: the recovery key is needed.
    for catching in [on(true, false, true, false), on(true, true, false, false)] {
        let (mut app, mut terminal, mut commands) = popup(catching);
        app.on_event(key(KeyCode::Char('c')));
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, " Enter recovery key ");
        app.on_event(click(col + 1, row));
        find(&screen(&mut app, &mut terminal), " Go on ");
        type_text(&mut app, RECOVERY_KEY);
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            sent(&mut commands),
            Some((
                _,
                CatchCmd::On {
                    may_lose: false,
                    ..
                }
            ))
        ));
    }
}

#[test]
fn turning_it_off_is_asked_once_more_and_says_what_is_lost() {
    let (mut app, mut terminal, mut commands) = popup(FINE);
    app.on_event(key(KeyCode::Char('c')));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("catch_on", text);
    let (col, row) = find(&text, " Turn off… ");
    app.on_event(click(col + 1, row));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Turn it off for your account?");
    assert!(!text.contains("is lost"), "{text}");
    // An Enter too many falls on Cancel.
    armed(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_none());
    assert!(matches!(form(&mut app).step, CatchStep::On(_)));
    armed(&mut app);
    app.on_event(key(KeyCode::Enter));
    // Not before the guard time.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_none());
    armed(&mut app);
    app.on_event(key(KeyCode::Enter));
    let (request, command) = sent(&mut commands).expect("turned off");
    assert!(matches!(command, CatchCmd::Off), "{command:?}");
    app.on_matrix(answered(request, CatchOutcome::Off));
    assert!(on_status(&app));
    assert!(toast(&app).starts_with("Off: "), "{}", toast(&app));
    // A device that cannot fetch what waits says that it is lost.
    let (mut app, mut terminal, _commands) = popup(on(true, false, true, false));
    app.on_event(key(KeyCode::Char('c')));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    insta::assert_snapshot!("catch_turn_off_loses", screen(&mut app, &mut terminal));
}

#[test]
fn starting_anew_over_a_stored_device_nobody_opens_takes_a_yes_and_no_typing() {
    let (mut app, mut terminal, mut commands) = popup(Catching::Off);
    app.on_event(key(KeyCode::Char('c')));
    type_text(&mut app, RECOVERY_KEY);
    app.on_event(key(KeyCode::Enter));
    let (request, command) = sent(&mut commands).expect("asked for");
    let CatchCmd::On { key: given, .. } = command else {
        panic!("not turned on");
    };
    app.on_matrix(answered(request, CatchOutcome::Loses(given)));
    insta::assert_snapshot!("catch_loses", screen(&mut app, &mut terminal));
    assert!(!format!("{app:?}").contains(RECOVERY_KEY));
    armed(&mut app);
    // The focus is on Cancel.
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands) {
        Some((_, CatchCmd::On { key, may_lose })) => {
            assert!(may_lose);
            assert_eq!(key.as_str(), RECOVERY_KEY);
        }
        other => panic!("{:?}", other.map(|(_, command)| command)),
    }
}

/// Right after recovery was set up the recovery key is at hand: it is offered there, and
/// never on by itself.
#[test]
fn it_is_offered_once_a_new_recovery_key_is_saved() {
    let shown = |catching: Option<Catching>| {
        let (mut app, terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        if let Some(catching) = catching {
            app.on_matrix(state(&app, catching));
        }
        arm(&mut app);
        shown_key(&mut app).unwrap().focus = 2;
        app.on_event(key(KeyCode::Enter));
        (app, terminal, commands)
    };
    let (mut app, mut terminal, mut commands) = shown(Some(Catching::Off));
    assert!(
        super::drain(&mut commands)
            .iter()
            .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::KeyConfirmed))),
        "the key counts as saved whatever is answered here"
    );
    insta::assert_snapshot!("catch_offer", screen(&mut app, &mut terminal));
    assert!(!format!("{app:?}").contains(RECOVERY_KEY));
    // An Enter too many as it appears does nothing: neither yes nor no.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_none());
    assert!(matches!(form(&mut app).step, CatchStep::Offer { .. }));
    armed(&mut app);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands) {
        Some((_, CatchCmd::On { key, may_lose })) => {
            assert!(!may_lose);
            assert_eq!(key.as_str(), RECOVERY_KEY);
        }
        other => panic!("{:?}", other.map(|(_, command)| command)),
    }
    let (mut app, _, mut commands) = shown(Some(Catching::Off));
    app.on_event(key(KeyCode::Esc));
    assert!(on_status(&app));
    assert!(sent(&mut commands).is_none());
    // Not where it is on, not to be had, or not known.
    for catching in [Some(FINE), Some(Catching::Unsupported), None] {
        let (app, _, _commands) = shown(catching);
        assert!(on_status(&app), "{catching:?}");
    }
}

/// "Make a new recovery key" on a device that cannot open what waits: said first, with
/// the choice to stop.
#[test]
fn a_new_recovery_key_that_loses_caught_messages_asks_first() {
    let (mut app, _, mut commands) = connected();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.perform(Action::Devices(Click::ResetRecoveryKey));
    super::drain(&mut commands);
    let asked = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        super::drain(commands)
            .into_iter()
            .find_map(|command| match command {
                MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, may_lose }) => {
                    Some((request, may_lose))
                }
                _ => None,
            })
    };
    super::new_key(&mut app);
    let (request, may_lose) = asked(&mut commands).expect("asked for");
    assert!(!may_lose);
    app.on_matrix(recovery(request, RecoveryOutcome::LosesCaught));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_loses_caught", text);
    find(&text, "Messages caught while you were logged out");
    // The focus is on Cancel, and nothing counts in the first moment.
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(asked(&mut commands), None);
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    let (_, may_lose) = asked(&mut commands).expect("asked for again");
    assert!(may_lose, "the yes goes along");
}

#[test]
fn from_the_command_palette_the_page_follows_the_servers_answer() {
    let (mut app, mut terminal, mut commands) = connected();
    assert_eq!(
        app.palette_context().catch_refused,
        None,
        "not asked yet is no reason to grey it"
    );
    app.perform(Action::Devices(Click::Catch));
    super::drain(&mut commands);
    find(&screen(&mut app, &mut terminal), "Asking your homeserver…");
    // News for a popup that was closed is not taken.
    app.on_matrix(devices(DevicesEvent::Catching {
        watch: 0,
        state: FINE,
    }));
    assert!(matches!(form(&mut app).step, CatchStep::Asking));
    app.on_matrix(state(&app, Catching::Off));
    assert!(form(&mut app).typing());
    // No answer: back, with the reason.
    let (mut app, _, _commands) = connected();
    app.perform(Action::Devices(Click::Catch));
    app.on_matrix(state(&app, Catching::Unknown));
    assert!(on_status(&app));
    assert!(toast(&app).starts_with("Not known yet"), "{}", toast(&app));
    // Turned off elsewhere while its page is open.
    let (mut app, _, _commands) = popup(FINE);
    app.on_event(key(KeyCode::Char('c')));
    app.on_matrix(state(&app, Catching::Off));
    assert!(on_status(&app));
}

/// What is on a phone's screen, whose notice has one row of some 35 letters.
fn on_a_phone(app: &mut App) -> String {
    screen(app, &mut Terminal::new(TestBackend::new(41, 23)).unwrap())
}

fn phone() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, _, commands) = connected();
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    (app, commands)
}

#[test]
fn without_a_connection_that_is_why_it_cannot_be_turned_on() {
    const WHY: &str = "The server could not be reached.";
    // The app knows it already: the palette says so, and so does the button.
    let (mut app, _commands) = phone();
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    app.perform(Action::OpenPalette);
    type_text(&mut app, "catch messages");
    app.on_event(key(KeyCode::Enter));
    let text = on_a_phone(&mut app);
    let said = text
        .split(['"', '│', '\n', ' '])
        .filter(|word| !word.is_empty());
    let said = said.collect::<Vec<_>>().join(" ");
    let whole = "Catch messages while logged out: the server could not be reached";
    assert!(said.contains(whole), "{text}");
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Setting(Setting::KeyBackup));
    assert!(
        app.catch_refusal_from_afar().is_some(),
        "the button is grey"
    );
    app.on_event(key(KeyCode::Char('c')));
    assert!(on_status(&app));
    find(&on_a_phone(&mut app), WHY);

    // The worker finds it out before the sync does.
    let (mut app, _commands) = phone();
    app.perform(Action::Devices(Click::Catch));
    assert!(matches!(form(&mut app).step, CatchStep::Asking));
    app.on_matrix(state(&app, Catching::Unreached));
    assert!(on_status(&app));
    find(&on_a_phone(&mut app), WHY);

    // What this device lacks is said all the same.
    let (mut app, _commands) = phone();
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Inactive,
        RecoveryStatus::NotSetUp,
    )));
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
    let why = Some("set up recovery first");
    assert_eq!(app.palette_context().catch_refused, why);
}

/// What the server said last is no answer once nothing reaches it: it takes the server to turn it
/// on, and the window asks anew as it opens.
#[test]
fn without_a_connection_an_earlier_answer_of_the_server_does_not_count() {
    const WHY: &str = "the server could not be reached";
    for before in [Catching::Off, FINE] {
        let (mut app, _commands) = phone();
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_matrix(state(&app, before));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.palette_context().catch_refused, None, "{before:?}");

        // From the palette, with the window closed again.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        assert_eq!(app.palette_context().catch_refused, Some(WHY), "{before:?}");
        app.perform(Action::Devices(Click::Catch));
        assert!(on_status(&app), "{before:?}");
        assert_eq!(toast(&app), crate::not_yet::UNREACHED, "{before:?}");
        app.on_event(key(KeyCode::Esc));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        assert_eq!(app.palette_context().catch_refused, None, "{before:?}");

        // The connection goes while the window is open.
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_matrix(state(&app, before));
        assert_eq!(app.catch_refusal_from_afar(), None, "{before:?}");
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        app.toast = None;
        app.on_event(key(KeyCode::Char('c')));
        if before == Catching::Off {
            assert!(
                app.catch_refusal_from_afar().is_some(),
                "the button is grey"
            );
            assert!(on_status(&app));
            assert_eq!(toast(&app), crate::not_yet::UNREACHED);
            let mut wide = Terminal::new(TestBackend::new(100, 40)).unwrap();
            let said = words(&mut app, &mut wide, STATUS);
            assert!(said.contains(&format!("changes that ({WHY}).")), "{said}");
        } else {
            // Where it is on its page says how it stands.
            assert!(matches!(form(&mut app).step, CatchStep::On(FINE)));
            assert!(app.toast.is_none());
        }
    }
}

#[test]
fn a_server_that_has_not_answered_is_asked_again_from_the_palette() {
    let (mut app, _commands) = phone();
    app.perform(Action::Devices(Click::Catch));
    app.on_matrix(state(&app, Catching::Unknown));
    assert!(on_status(&app));
    find(&on_a_phone(&mut app), "Not known yet, try again shortly");
    // While the popup is open it keeps asking by itself, and the button says what it has heard.
    assert!(app.catch_refusal_from_afar().is_some());
    for heard in [Catching::Unknown, Catching::Unreached] {
        app.on_matrix(state(&app, heard));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.palette_context().catch_refused, None, "{heard:?}");
        app.perform(Action::Devices(Click::Catch));
        assert!(matches!(form(&mut app).step, CatchStep::Asking));
        app.on_event(key(KeyCode::Esc));
    }
}

#[test]
fn fetching_shows_how_far_it_is_and_says_how_it_ended() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(fetching(Fetching::Running { events: 0, keys: 0 }));
    find(&screen(&mut app, &mut terminal), "fetching missed messages");
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_matrix(fetching(Fetching::Running {
        events: 1200,
        keys: 35,
    }));
    let said = words(&mut app, &mut terminal, STATUS);
    assert!(
        said.contains("Fetching messages from while you were logged out"),
        "{said}"
    );
    assert!(said.contains("35 message keys"), "{said}");
    app.on_matrix(fetching(Fetching::Done { keys: 36 }));
    assert!(toast(&app).contains("36 message keys"), "{}", toast(&app));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("Fetching messages"), "{text}");
    // Nothing waited: nothing is said.
    app.toast = None;
    app.on_matrix(fetching(Fetching::Done { keys: 0 }));
    assert_eq!(toast(&app), "");
    app.on_matrix(fetching(Fetching::Failed(Some("it took too long"))));
    assert!(toast(&app).contains("it took too long"), "{}", toast(&app));
    assert!(toast(&app).contains("still wait"), "{}", toast(&app));
    // Tried again unasked: another failure is no news.
    app.toast = None;
    app.on_matrix(fetching(Fetching::Failed(None)));
    assert_eq!(toast(&app), "");
}

/// A request that hung with the worker does not hold anything up after a restart, and the
/// answer to one of an earlier session is not taken.
#[test]
fn a_restart_of_the_worker_forgets_what_was_under_way() {
    let (mut app, _, mut commands) = popup(on(true, true, true, true));
    app.on_event(key(KeyCode::Char('c')));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent(&mut commands).expect("tried again");
    app.on_matrix(fetching(Fetching::Running { events: 1, keys: 1 }));
    app.on_matrix(MatrixEvent::Error("temporary failure".to_owned()));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.devices.catch_request.is_none());
    assert!(app.devices.fetching.is_none());
    assert!(form(&mut app).request.is_none());
    app.on_matrix(answered(request, CatchOutcome::Off));
    assert!(!toast(&app).starts_with("Off: "), "{}", toast(&app));
}

/// On a phone every page of it has its words and its buttons whole, and the field to type
/// into.
#[test]
fn every_page_fits_a_phone() {
    let steps: Vec<(&str, CatchStep)> = vec![
        ("asking", CatchStep::Asking),
        ("key", CatchStep::key(false)),
        (
            "wrong key",
            CatchStep::Key {
                field: crate::lineedit::LineEdit::secret(),
                rejected: true,
                go_on: false,
            },
        ),
        ("go on", CatchStep::key(true)),
        (
            "offer",
            CatchStep::Offer {
                key: RecoveryKey::new(RECOVERY_KEY.to_owned()),
            },
        ),
        ("on", CatchStep::On(FINE)),
        ("all wrong", CatchStep::On(on(false, false, false, false))),
        ("off", CatchStep::TurnOff { loses: true }),
        (
            "loses",
            CatchStep::Loses {
                key: RecoveryKey::new(RECOVERY_KEY.to_owned()),
            },
        ),
        ("failed", CatchStep::Failed("It broke. ".repeat(18))),
    ];
    for (width, height, key_bar) in [(41, 23, true), (36, 24, false), (36, 24, true)] {
        for (what, step) in &steps {
            let (mut app, _, _commands) = popup(Catching::Off);
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(key_bar);
            app.on_event(key(KeyCode::Char('c')));
            form(&mut app).step = step.clone();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let text = screen(&mut app, &mut terminal);
            let at = format!("{what} at {width}x{height}, key bar {key_bar}:\n{text}");
            for (label, click) in form(&mut app).buttons() {
                let id = HitId::Do(Action::Devices(click));
                let rect = app
                    .hits
                    .rect_of(id)
                    .unwrap_or_else(|| panic!("no {label:?}: {at}"));
                assert_eq!(
                    rect.width as usize,
                    crate::text::width(label),
                    "{label:?} cut: {at}"
                );
                assert_eq!(app.hits.at(rect.x, rect.y), Some(id), "{label:?}: {at}");
            }
            if form(&mut app).typing() {
                find(&text, "Recovery key");
            }
            // Its words are those of a screen with room to spare.
            const TITLE: &str = "Catch messages while logged out";
            let shown = words(&mut app, &mut terminal, TITLE);
            let mut tall = Terminal::new(TestBackend::new(width, 80)).unwrap();
            assert_eq!(shown, words(&mut app, &mut tall, TITLE), "{at}");
            if key_bar && width == 41 && *what == "offer" {
                insta::assert_snapshot!("catch_offer_phone", text);
            }
        }
    }
}

/// The two pages of others that speak of it: what a new recovery key loses, and how the
/// account's keys are kept.
#[test]
fn what_other_pages_say_of_it_fits_a_phone() {
    // (A quotation mark may stand on the line before its word.)
    let joined = |text: &str| text.split_whitespace().collect::<String>();
    let mut cut = String::new();
    for (width, height, key_bar) in [(41, 23, true), (36, 24, false), (36, 24, true)] {
        let mut whole = |app: &mut App, title: &str, said: &str| {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(key_bar);
            let mut phone = Terminal::new(TestBackend::new(width, height)).unwrap();
            if !joined(&words(app, &mut phone, title)).contains(&joined(said)) {
                let text = screen(app, &mut phone);
                cut.push_str(&format!("{said} at {width}x{height}, {key_bar}:\n{text}\n"));
            }
        };
        let (mut app, _, mut commands) = connected();
        app.perform(Action::Devices(Click::ResetRecoveryKey));
        super::drain(&mut commands);
        super::new_key(&mut app);
        let request = super::drain(&mut commands)
            .into_iter()
            .find_map(|command| match command {
                MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, .. }) => Some(request),
                _ => None,
            })
            .unwrap();
        app.on_matrix(recovery(request, RecoveryOutcome::LosesCaught));
        let losing = "Messages caught while you were logged out, and not fetched yet, will be \
                      lost: this device has no key for them. To keep them, cancel, and enter \
                      the recovery key you have now under “Catch messages”. Make a new one only \
                      if you no longer have it.";
        whole(&mut app, "New recovery key", losing);
        // How the backup is comes after what is wrong here. (That it is on or off stands on
        // its button.)
        for state in [
            on(true, false, true, false),
            on(false, false, true, false),
            on(true, true, false, false),
        ] {
            let (mut app, _, _commands) = popup(state);
            let lines =
                crate::catching::catch_lines(app.verify.security, Some(state), false, false);
            assert!(!lines.is_empty(), "{state:?}");
            for (_, line) in lines {
                whole(&mut app, "Key backup and recovery", &line);
            }
        }
    }
    assert!(cut.is_empty(), "{cut}");
}

/// The recovery key is neither printed nor held on to: not by the commands, not by the
/// answers, not by the pages.
#[test]
fn no_debug_output_of_it_holds_the_recovery_key() {
    let given = || RecoveryKey::new(RECOVERY_KEY.to_owned());
    let texts = [
        format!(
            "{:?}",
            MatrixCmd::Devices(DevicesCmd::Catch {
                request: 1,
                command: CatchCmd::On {
                    key: given(),
                    may_lose: true,
                },
            })
        ),
        format!("{:?}", answered(1, CatchOutcome::Loses(given()))),
        format!(
            "{:?}",
            answered(1, CatchOutcome::Failed("said by @bob:example.org".into()))
        ),
        format!("{:?}", CatchForm::offer(given())),
        {
            let mut typed = CatchForm::open(Some(Catching::Off));
            typed.field_mut().unwrap().set(RECOVERY_KEY);
            format!("{typed:?}")
        },
    ];
    for text in texts {
        assert!(!text.contains("EsTx") && !text.contains("bob"), "{text}");
    }
}

/// Asked to confirm a logout with the feature on, the settings say that what is sent
/// meanwhile is caught, once the worker has said so; the logout does not wait for it.
#[test]
fn the_question_before_a_logout_says_that_messages_are_caught() {
    const LINE: &str = "Messages sent while you are logged out are caught: your recovery key \
                        fetches them.";
    let asked = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        let sent = super::drain(commands);
        match sent.as_slice() {
            [
                MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request }),
                MatrixCmd::AskQueued { .. },
            ] => *request,
            other => panic!("not one question of each: {other:?}"),
        }
    };
    let said = |request, caught| devices(DevicesEvent::CatchesAfterLogout { request, caught });
    let settings = || {
        let (mut app, _, mut commands) = with_recovery();
        // (The rows above are drawn too: not with what this machine has.)
        app.notes =
            crate::app::notes::NotesState::new(&Config::default(), &crate::probes::NothingHere);
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: crate::matrix::Queued::Nothing,
            drafts: Vec::new(),
        });
        app.modal = Some(Modal::Settings(crate::modal::SettingsMenu::select_on(
            Setting::Logout,
            false,
            app.platform,
        )));
        super::drain(&mut commands);
        let terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        (app, terminal, commands)
    };
    let hint = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        let words = words(app, terminal, "Settings");
        let key = if app.key_bar { "Tap" } else { "Enter" };
        assert!(words.contains(&format!("{key} again logs out")), "{words}");
        words
    };

    // Until the answer is there, the question is as ever.
    let (mut app, mut terminal, mut commands) = settings();
    app.on_event(key(KeyCode::Enter));
    let request = asked(&mut commands);
    let text = hint(&mut app, &mut terminal);
    assert!(!text.contains("caught"), "{text}");
    app.on_matrix(said(request, true));
    let text = hint(&mut app, &mut terminal);
    assert!(text.contains(LINE), "{text}");
    assert!(text.contains("Ends this session."), "{text}");
    insta::assert_snapshot!("logout_caught", screen(&mut app, &mut terminal));
    // Asked again, the answer to the earlier question is not taken, nor is one that comes
    // while nothing is asked.
    app.on_event(key(KeyCode::Up));
    app.on_matrix(said(request, true));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    let again = asked(&mut commands);
    assert_ne!(again, request);
    app.on_matrix(said(request, true));
    let text = hint(&mut app, &mut terminal);
    assert!(!text.contains("caught"), "{text}");
    // Off, not supported, not known: no line.
    app.on_matrix(said(again, false));
    let text = hint(&mut app, &mut terminal);
    assert!(!text.contains("caught"), "{text}");

    // An answer for a popup that is closed changes nothing.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    let request = asked(&mut commands);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_matrix(said(request, true));
    assert!(app.modal.is_none());

    // The logout does not wait for the answer.
    let (mut app, _, mut commands) = settings();
    app.on_event(key(KeyCode::Enter));
    asked(&mut commands);
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    let sent = super::drain(&mut commands);
    assert!(matches!(sent.as_slice(), [MatrixCmd::Logout]), "{sent:?}");

    // What a logout loses is said as well, and first: it stays true. Whole on a phone too.
    let (mut app, _, mut commands) = settings();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Inactive,
        RecoveryStatus::Ready,
    )));
    super::drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    let request = asked(&mut commands);
    app.on_matrix(said(request, true));
    let mut phone = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let text = hint(&mut app, &mut phone);
    assert!(text.contains(LINE), "{text}");
    let lost = text
        .find("Key backup is not on: encrypted messages read here may not open again")
        .unwrap_or_else(|| panic!("what it loses: {text}"));
    assert!(lost < text.find(LINE).unwrap(), "{text}");
    insta::assert_snapshot!("logout_caught_phone", screen(&mut app, &mut phone));
}
