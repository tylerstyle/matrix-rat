mod catching;
mod recovery;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::Action;
use crate::app::App;
use crate::config::Config;
use crate::devices::{Click, KeysStage, SessionStage};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{
    BackupStatus, BackupUpload, DeviceTrust, DevicesCmd, DevicesEvent, Identity, MatrixCmd,
    MatrixEvent, MatrixHandle, OwnKeys, RecoveryStatus, Retried, RoomCategory, RoomSummary,
    Security, ServerBackup, Session, SessionList, SessionTrust, SignOutOutcome,
};
use crate::modal::{Modal, Setting};
use crate::model::{ItemRef, Message, MsgKind, UtdWhy};
use crate::ui;
use crate::verify::VerifyPopup;

pub(super) const ROOM: &str = "!room:example.org";
/// The message that could not be decrypted.
pub(super) const EVENT: &str = "$ev2:example.org";
/// Midday, so that the date is the same in (nearly) every time zone.
const SEEN: u64 = 1_699_963_200_000;

pub(in crate::app) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(in crate::app) fn click(col: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

pub(in crate::app) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

pub(in crate::app) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

pub(in crate::app) fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let col = crate::text::width(&line[..byte]);
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

pub(in crate::app) fn toast(app: &App) -> &str {
    app.toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or("")
}

pub(in crate::app) fn security(
    device: DeviceTrust,
    backup: BackupStatus,
    recovery: RecoveryStatus,
) -> Security {
    Security {
        device,
        identity: Identity::Present,
        replaced: false,
        signing_keys: device == DeviceTrust::Verified,
        master_key: device == DeviceTrust::Verified,
        other_devices: true,
        devices: 3,
        recovery,
        backup,
        own_keys: OwnKeys::There,
    }
}

pub(in crate::app) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    )));
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        encrypted: false,
        id: ROOM.into(),
        name: "Rats".into(),
        category: RoomCategory::Room,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: ROOM.into(),
        generation: app.generation,
        messages: vec![
            Message {
                id: "e1".into(),
                item: Some(ItemRef::Event("$ev1:example.org".into())),
                sender: "bob".into(),
                sender_id: Some("@bob:example.org".into()),
                body: "hello from bob".into(),
                day: "Today".into(),
                time: "12:00".into(),
                ..Message::default()
            },
            Message {
                id: "e2".into(),
                item: Some(ItemRef::Event("$ev2:example.org".into())),
                sender: "bob".into(),
                sender_id: Some("@bob:example.org".into()),
                kind: MsgKind::Undecryptable,
                // (Without the reason it keeps its words, whatever this device is.)
                body: UtdWhy::HistoryNeedsVerification.text().into(),
                day: "Today".into(),
                time: "12:01".into(),
                ..Message::default()
            },
        ],
        reached_start: false,
        detached: None,
    });
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal, commands)
}

/// The messages of [`connected`] once more, the second one not decrypted because of `why`.
pub(super) fn locked(app: &App, why: UtdWhy) -> MatrixEvent {
    let mut messages = app.messages().to_vec();
    messages[1].utd = Some(why);
    messages[1].body = why.text().to_owned();
    MatrixEvent::Timeline {
        room_id: ROOM.into(),
        generation: app.generation,
        messages,
        reached_start: false,
        detached: None,
    }
}

pub(in crate::app) fn drain(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    let mut out = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        out.push(cmd);
    }
    out
}

fn session(id: &str, name: Option<&str>, current: bool, trust: SessionTrust) -> Session {
    Session {
        device_id: id.into(),
        name: name.map(str::to_owned),
        last_seen: Some(SEEN),
        last_ip: Some("192.0.2.7".into()),
        current,
        trust,
    }
}

pub(in crate::app) fn sessions() -> SessionList {
    let mut old = session("OLDDEVICE", None, false, SessionTrust::NoKeys);
    old.last_seen = None;
    old.last_ip = None;
    SessionList {
        sessions: vec![
            session(
                "THISDEVICE",
                Some("matrix-rat on laptop"),
                true,
                SessionTrust::Verified,
            ),
            session(
                "PHONEDEVICE",
                Some("Element Android"),
                false,
                SessionTrust::Unverified,
            ),
            old,
        ],
        vouched: true,
    }
}

pub(in crate::app) fn devices(event: DevicesEvent) -> MatrixEvent {
    MatrixEvent::Devices(event)
}

/// News for the popup that is open.
pub(in crate::app) fn listed(app: &App, list: Result<SessionList, String>) -> MatrixEvent {
    devices(DevicesEvent::List {
        watch: app.devices.watch.unwrap_or(0),
        list,
    })
}

pub(super) fn backed(app: &App, server: ServerBackup, upload: BackupUpload) -> MatrixEvent {
    devices(DevicesEvent::Backup {
        watch: app.devices.watch.unwrap_or(0),
        server,
        upload,
    })
}

pub(super) fn present(keys: u64) -> ServerBackup {
    ServerBackup::Present {
        keys,
        version: "7".into(),
    }
}

pub(super) fn retried(event_id: &str, result: Result<Retried, String>) -> MatrixEvent {
    MatrixEvent::DecryptionRetried {
        room_id: ROOM.into(),
        event_id: event_id.into(),
        result,
    }
}

/// The sessions popup, open and filled.
pub(super) fn with_sessions() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = connected();
    drain(&mut commands);
    app.perform(Action::Setting(Setting::Sessions));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [
            MatrixCmd::Devices(DevicesCmd::Watch(Some(_))),
            MatrixCmd::Devices(DevicesCmd::GrantSupport { .. })
        ]
    ));
    app.on_matrix(listed(&app, Ok(sessions())));
    (app, terminal, commands)
}

pub(super) fn sign_out_stage(app: &App) -> &crate::devices::SignOut {
    match &app.modal {
        Some(Modal::Sessions(popup)) => match &popup.stage {
            SessionStage::SignOut(sign_out) => sign_out,
            other => panic!("not signing out: {other:?}"),
        },
        other => panic!("no sessions popup: {other:?}"),
    }
}

pub(super) fn on_status(app: &App) -> bool {
    matches!(&app.modal, Some(Modal::Keys(popup)) if matches!(popup.stage, KeysStage::Status))
}

/// Selects the phone and confirms signing it out; returns the request's number.
pub(super) fn ask_to_sign_out(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    match drain(commands).as_slice() {
        [MatrixCmd::Devices(DevicesCmd::SignOut { request, .. })] => *request,
        other => panic!("{other:?}"),
    }
}

/// What a made-up recovery key looks like.
const RECOVERY_KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";

pub(super) fn set_up_form(app: &mut App) -> Option<&mut crate::recovery::SetUpForm> {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::SetUp(form) => Some(form),
            _ => None,
        },
        _ => None,
    }
}

fn shown_key(app: &mut App) -> Option<&mut crate::recovery::ShownKey> {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Key(shown) => Some(shown),
            _ => None,
        },
        _ => None,
    }
}

/// The guard time is over (rather than waited for).
fn arm(app: &mut App) {
    if let Some(form) = set_up_form(app) {
        form.armed_at = None;
    }
    if let Some(shown) = shown_key(app) {
        shown.shown_at = crate::time::Instant::now()
            .checked_sub(crate::recovery::KEY_GUARD)
            .unwrap();
    }
}

/// Says yes to a new key, on the page that asks and on the one that asks again.
fn new_key(app: &mut App) {
    for step in ["Ask", "Sure"] {
        let form = set_up_form(app).expect("the question");
        assert!(format!("{form:?}").contains(step), "{form:?}");
        arm(app);
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
    }
}

fn recovery(request: u64, outcome: crate::matrix::RecoveryOutcome) -> MatrixEvent {
    devices(DevicesEvent::Recovery { request, outcome })
}

fn done(reset_left: bool) -> crate::matrix::RecoveryOutcome {
    crate::matrix::RecoveryOutcome::Done {
        key: crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned()),
        old_key_left: reset_left,
    }
}

/// An account without recovery and without a backup, on a verified device that has
/// all of its signing keys (it made them).
fn without_recovery() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, _, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Inactive,
        RecoveryStatus::NotSetUp,
    )));
    drain(&mut commands);
    // The smallest screen popups are made for.
    let terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    (app, terminal, commands)
}

/// The request a set-up (or new key) step sent, if it sent one.
fn sent_recovery(commands: &mut UnboundedReceiver<MatrixCmd>) -> Option<(u64, Option<String>)> {
    drain(commands)
        .into_iter()
        .find_map(|command| match command {
            MatrixCmd::Devices(DevicesCmd::SetUpRecovery { request, password }) => Some((
                request,
                password.map(|password| password.as_str().to_owned()),
            )),
            MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, .. }) => {
                Some((request, None))
            }
            _ => None,
        })
}

/// Recovery set up and ready, on a verified device: a new key can be made here.
fn with_recovery() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = without_recovery();
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    )));
    drain(&mut commands);
    (app, terminal, commands)
}

pub(super) fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-app-devices-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn export_form(app: &mut App) -> &mut crate::devices::ExportForm {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Export(form) => form,
            other => panic!("not exporting: {other:?}"),
        },
        other => panic!("no keys popup: {other:?}"),
    }
}

pub(super) fn import_form(app: &mut App) -> &mut crate::devices::ImportForm {
    match &mut app.modal {
        Some(Modal::Keys(popup)) => match &mut popup.stage {
            KeysStage::Import(form) => form,
            other => panic!("not importing: {other:?}"),
        },
        other => panic!("no keys popup: {other:?}"),
    }
}

/// Fills both passphrase fields and presses Enter in the last one.
pub(super) fn retype(app: &mut App, first: &str, second: &str) {
    let form = export_form(app);
    form.passphrase.set(first);
    form.again.set(second);
    form.focus = 2;
    app.on_event(key(KeyCode::Enter));
}

#[test]
fn news_for_a_popup_that_was_closed_is_dropped_also_when_it_was_reopened_at_once() {
    let (mut app, mut terminal, mut commands) = with_sessions();
    let first = app.devices.watch.unwrap();
    app.on_matrix(backed(&app, present(5), BackupUpload::Idle));
    // Closed and opened again before a tick could tell the worker.
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Setting(Setting::KeyBackup));
    let second = app.devices.watch.unwrap();
    assert_ne!(first, second);
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Watch(Some(id)))] if *id == second
        ),
        "{sent:?}"
    );
    // Nothing of the first opening is left: neither the list nor the backup.
    assert!(app.devices.list.is_none());
    assert_eq!(app.devices.backup, ServerBackup::Unknown);
    assert_eq!(app.devices.upload, BackupUpload::Unknown);
    // The old watcher's last words arrive: not for this popup.
    app.on_matrix(devices(DevicesEvent::List {
        watch: first,
        list: Ok(sessions()),
    }));
    app.on_matrix(devices(DevicesEvent::Backup {
        watch: first,
        server: present(5),
        upload: BackupUpload::Idle,
    }));
    assert!(app.devices.list.is_none());
    assert_eq!(app.devices.backup, ServerBackup::Unknown);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Could not ask the server");
    assert!(!text.contains("The server has a key backup"));
    // The new one's are.
    app.on_matrix(backed(&app, present(6), BackupUpload::Idle));
    find(
        &screen(&mut app, &mut terminal),
        "(version 7): 6 message keys.",
    );
    // A tick while it is open sends nothing; closed, one stop.
    app.on_tick();
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));
    app.on_tick();
    app.on_tick();
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Devices(DevicesCmd::Watch(None))]
    ));
    // News after closing changes nothing either.
    app.on_matrix(devices(DevicesEvent::Backup {
        watch: second,
        server: ServerBackup::Missing,
        upload: BackupUpload::Unknown,
    }));
    assert_eq!(app.devices.backup, present(6));
}

#[test]
fn secrets_are_pasted_as_they_are_and_only_into_their_fields() {
    let dir = scratch("paste");
    let file = dir.join("element-keys.txt");
    std::fs::write(&file, b"-----BEGIN MEGOLM SESSION DATA-----").unwrap();
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    // A passphrase with spaces at both ends, pasted: every space counts, as when
    // it is typed. Only the first line is taken.
    app.perform(Action::Devices(Click::Export));
    drain(&mut commands);
    let target = dir.join("keys.txt");
    export_form(&mut app).path.set(target.to_str().unwrap());
    export_form(&mut app).focus = 1;
    app.on_event(InputEvent::Paste("  correct horse  \nnot this".into()));
    assert_eq!(
        export_form(&mut app).passphrase.as_str(),
        "  correct horse  "
    );
    app.on_event(key(KeyCode::Enter));
    // The repetition without the spaces is a different passphrase.
    app.on_event(InputEvent::Paste("correct horse".into()));
    app.on_event(key(KeyCode::Enter));
    find(
        &screen(&mut app, &mut terminal),
        "The two passphrases differ.",
    );
    assert_eq!(export_form(&mut app).focus, 2);
    assert!(drain(&mut commands).is_empty());
    // A paste clears the error it answers.
    export_form(&mut app).again.set("");
    app.on_event(InputEvent::Paste("  correct horse  ".into()));
    assert!(export_form(&mut app).error.is_none());
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Devices(DevicesCmd::ExportKeys { passphrase, .. })]
                if passphrase.as_str() == "  correct horse  "
        ),
        "{sent:?}"
    );
    // The file field keeps the usual ways: trimmed, one line.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Char('e')));
    export_form(&mut app).path.set("");
    export_form(&mut app).focus = 0;
    app.on_event(InputEvent::Paste("  /tmp/x.txt  \n".into()));
    assert_eq!(export_form(&mut app).path.as_str(), "/tmp/x.txt");
    // Too short: back to the passphrase itself, not to its repetition.
    export_form(&mut app).path.set(target.to_str().unwrap());
    retype(&mut app, "short", "short");
    assert_eq!(export_form(&mut app).focus, 1);
    // A folder is not a file to write.
    export_form(&mut app).path.set(dir.to_str().unwrap());
    retype(&mut app, "correct horse", "correct horse");
    find(&screen(&mut app, &mut terminal), "That is a folder.");
    assert_eq!(export_form(&mut app).focus, 0);
    assert!(drain(&mut commands).is_empty());

    // Import: a file's path pasted into the passphrase field is a passphrase,
    // not a dropped file.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Char('i')));
    import_form(&mut app).focus = 1;
    let dropped = format!("{}", file.display());
    app.on_event(InputEvent::Paste(dropped.clone()));
    assert!(import_form(&mut app).path.is_empty());
    assert_eq!(import_form(&mut app).passphrase.as_str(), dropped);
    // A folder is not a key file.
    import_form(&mut app).path.set(dir.to_str().unwrap());
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "That is a folder.");
    assert!(drain(&mut commands).is_empty());

    // The account password, when signing a session out.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Setting(Setting::Sessions));
    app.on_matrix(listed(&app, Ok(sessions())));
    drain(&mut commands);
    let request = ask_to_sign_out(&mut app, &mut commands);
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::NeedsPassword,
    }));
    // Nothing typed: said, not passed over.
    app.on_event(key(KeyCode::Enter));
    find(
        &screen(&mut app, &mut terminal),
        "Enter your account password.",
    );
    assert!(drain(&mut commands).is_empty());
    app.on_event(InputEvent::Paste(" pass word \r\n".into()));
    assert!(sign_out_stage(&app).error.is_none());
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Devices(DevicesCmd::SignOut { password: Some(password), .. })]
                if password.as_str() == " pass word "
        ),
        "{sent:?}"
    );
    // The other secrets go the same way: the login password, the recovery key,
    // the password for setting up cross-signing.
    app.modal = Some(Modal::Recovery(crate::modal::RecoveryForm::default()));
    app.on_event(InputEvent::Paste(" EsTj 1234 ".into()));
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    assert!(
        matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == " EsTj 1234 "),
        "{sent:?}"
    );
    let mut set_up = VerifyPopup::set_up();
    set_up.password = Some(crate::lineedit::LineEdit::secret());
    set_up.field_focused = true;
    app.modal = Some(Modal::Verify(set_up));
    app.on_event(InputEvent::Paste(" pw ".into()));
    assert!(matches!(&app.modal, Some(Modal::Verify(popup))
            if popup.password.as_ref().is_some_and(|typed| typed.as_str() == " pw ")));
    let mut login = crate::modal::LoginForm::new(None);
    login.focus = 2;
    app.modal = Some(Modal::Login(login));
    app.on_event(InputEvent::Paste(" pw ".into()));
    // The user name next to it is not a secret and is trimmed as before.
    if let Some(Modal::Login(form)) = &mut app.modal {
        assert_eq!(form.password.as_str(), " pw ");
        form.focus = 1;
    }
    app.on_event(InputEvent::Paste(" alice ".into()));
    assert!(matches!(&app.modal, Some(Modal::Login(form)) if form.username.as_str() == "alice"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn logging_out_closes_the_popups_and_drops_late_news() {
    let (mut app, _terminal, mut commands) = with_sessions();
    assert_eq!(app.devices.sessions().len(), 3);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    assert!(app.devices.list.is_none());
    assert!(app.devices.watch.is_none());
    app.on_matrix(listed(&app, Ok(sessions())));
    app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request: 1,
        outcome: SignOutOutcome::Done,
    }));
    app.on_matrix(retried(EVENT, Ok(Retried::Decrypted)));
    assert!(app.devices.list.is_none());
    assert_eq!(app.devices.backup, ServerBackup::Unknown);
    assert_eq!(toast(&app), "");
    drain(&mut commands);
    // Without an account neither popup opens.
    app.perform(Action::Setting(Setting::Sessions));
    app.perform(Action::Devices(Click::Export));
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    assert!(drain(&mut commands).is_empty());
    // The demo has none either.
    let mut demo = App::new(&Config::default(), std::path::PathBuf::new(), None);
    demo.perform(Action::Setting(Setting::KeyBackup));
    assert!(demo.modal.is_none());
    assert!(toast(&demo).contains("demo"));
}
