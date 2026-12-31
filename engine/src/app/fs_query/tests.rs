//! The tests of `app/fs_query.rs`: questions about the user's disk, answered in time, too late
//! or not at all.

use super::*;
use crate::app::ComposeMode;
use crate::config::Config;
use crate::devices::KeysStage;
use crate::input::{KeyCode, KeyModifiers};
use crate::manage::{OnTop, SettingSubview};
use crate::matrix::{
    DevicesCmd, ManageCmd, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
};
use crate::modal::Modal;
use crate::people::OwnProfilePopup;

fn live_app() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
    let (handle, cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.set_async_fs_queries(true);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        },
        RoomSummary {
            id: "!b:x".to_owned(),
            name: "Room B".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        },
    ]));
    (app, cmds)
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-fs-query-{label}-{}-{}",
        std::process::id(),
        crate::time::Instant::now().elapsed().as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tiny_png_bytes() -> Vec<u8> {
    // Minimal valid 1x1 RGB PNG.
    let mut out = Vec::new();
    let img = image::RgbImage::from_pixel(1, 1, image::Rgb([10, 20, 30]));
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// With `async_fs_queries` enabled, `/upload` Tab completion, `/upload <file>` Enter,
/// and `send_attachments` queue `FsQuery` work off the UI thread and drop stale replies
/// if the user keeps typing before a reply returns (`A4-9`, `S-8`).
#[tokio::test]
async fn upload_completion_command_and_send_run_off_ui_thread_and_drop_stale_replies() {
    let dir = temp_dir("upload");
    let file_path = dir.join("notes.txt");
    std::fs::write(&file_path, b"hello attachment").unwrap();

    let (mut app, mut cmds) = live_app();
    while cmds.try_recv().is_ok() {}

    // 1. Tab completion emits FsQuery without mutating composer synchronously, and shows
    // a visible "Looking…" busy hint.
    let prefix = format!("/upload {}/not", dir.display());
    app.composer.set_text(&prefix);
    assert!(app.attach_key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(
        app.composer.text(),
        prefix,
        "must not complete synchronously"
    );
    assert_eq!(app.fs_busy_hint(), Some("Looking…"));
    let queries = app.take_fs_queries();
    assert_eq!(queries.len(), 1);
    let stale_query = queries.into_iter().next().unwrap();

    // User keeps typing before the completion returns -> stale reply is dropped!
    let edited = format!("/upload {}/other", dir.display());
    app.composer.set_text(&edited);
    let stale_reply = tokio::task::spawn_blocking(move || stale_query.run())
        .await
        .unwrap();
    app.on_fs_reply(stale_reply);
    assert_eq!(
        app.composer.text(),
        edited,
        "stale completion reply must be dropped after user kept typing"
    );

    // Fresh Tab completion on unmodified composer applies cleanly.
    app.composer.set_text(&prefix);
    assert!(app.attach_key(KeyCode::Tab, KeyModifiers::NONE));
    let query = app.take_fs_queries().into_iter().next().unwrap();
    let reply = tokio::task::spawn_blocking(move || query.run())
        .await
        .unwrap();
    app.on_fs_reply(reply);
    assert!(
        app.composer.text().ends_with("notes.txt"),
        "fresh completion reply must complete path, got {:?}",
        app.composer.text()
    );
    assert_eq!(app.fs_busy_hint(), None);

    // 2. Enter on `/upload <path>` queues UploadCommand off-thread and attaches on reply.
    assert!(app.upload_command());
    assert!(
        app.attachments().is_empty(),
        "upload_command must not stat synchronously when async_fs_queries is on"
    );
    assert_eq!(app.fs_busy_hint(), Some("Checking file…"));
    let query = app.take_fs_queries().into_iter().next().unwrap();
    let reply = tokio::task::spawn_blocking(move || query.run())
        .await
        .unwrap();
    app.on_fs_reply(reply);
    assert_eq!(app.attachments().len(), 1);

    // 3. Sending attached path file queues SendAttachmentsCheck off-thread and sends on reply.
    assert!(app.send_attachments());
    assert_eq!(app.fs_busy_hint(), Some("Checking attached files…"));
    assert!(
        cmds.try_recv().is_err(),
        "send_attachments must wait for off-thread stat reply before sending"
    );
    let query = app.take_fs_queries().into_iter().next().unwrap();
    let reply = tokio::task::spawn_blocking(move || query.run())
        .await
        .unwrap();
    app.on_fs_reply(reply);
    let mut sent = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::SendFiles { .. }) {
            sent = true;
        }
    }
    assert!(
        sent,
        "SendFiles must fire once SendAttachmentsCheck succeeds"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Typing into the composer (or switching compose mode) while `SendAttachmentsCheck`
/// runs MUST abort the send, keep the newly typed text intact, and show a toast asking the
/// user to press Enter again.
#[tokio::test]
async fn send_attachments_aborts_and_keeps_composer_if_text_changed_mid_check() {
    let dir = temp_dir("m1-caption");
    let file_path = dir.join("doc.txt");
    std::fs::write(&file_path, b"payload").unwrap();

    let (mut app, mut cmds) = live_app();
    app.attach_files(vec![upload::check(&file_path).unwrap()]);
    app.composer.set_text("look");
    while cmds.try_recv().is_ok() {}

    assert!(app.send_attachments());
    let q = app.take_fs_queries().into_iter().next().unwrap();

    // User keeps typing before the off-thread stat finishes.
    app.composer.insert(" and this one is older");
    let reply = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(reply);

    assert!(
        cmds.try_recv().is_err(),
        "SendFiles MUST NOT fire when composer changed mid-check"
    );
    assert_eq!(
        app.composer.text(),
        "look and this one is older",
        "newly typed text MUST NOT be wiped"
    );
    assert_eq!(
        app.attachments().len(),
        1,
        "attachment must remain attached"
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Press Enter again")),
        "expected retry toast, got {:?}",
        app.toast
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A hung `pending_send` check clears on removing the attachment, switching rooms,
/// or hitting `FS_QUERY_TIMEOUT` (2 s), so sending in any room is never wedged.
#[test]
fn pending_send_clears_on_attachment_removal_room_switch_and_timeout() {
    let dir = temp_dir("m2-clear");
    let file_a = dir.join("a.txt");
    let file_b = dir.join("b.txt");
    std::fs::write(&file_a, b"a").unwrap();
    std::fs::write(&file_b, b"b").unwrap();

    let (mut app, _cmds) = live_app();
    app.attach_files(vec![upload::check(&file_a).unwrap()]);
    assert!(app.send_attachments());
    assert!(app.fs_queries.pending_send.is_some());
    let _ = app.take_fs_queries();

    // 1. Removing the attachment clears pending_send immediately.
    app.remove_attachment(0);
    assert!(app.fs_queries.pending_send.is_none());
    assert_eq!(app.fs_busy_hint(), None);

    // 2. Switching rooms clears pending_send immediately.
    app.attach_files(vec![upload::check(&file_a).unwrap()]);
    assert!(app.send_attachments());
    assert!(app.fs_queries.pending_send.is_some());
    let _ = app.take_fs_queries();
    app.show_room(1);
    assert!(
        app.fs_queries.pending_send.is_none(),
        "switching rooms must clear pending_send"
    );

    // 3. Timeout (2 s) clears pending_send with a truthful toast, allowing a retry.
    app.attach_files(vec![upload::check(&file_b).unwrap()]);
    assert!(app.send_attachments());
    assert!(app.fs_queries.pending_send.is_some());
    let started = app.fs_queries.pending_send.as_ref().unwrap().started_at;
    let _ = app.take_fs_queries();
    app.tick_fs_queries_at(started + FS_QUERY_TIMEOUT);
    assert!(app.fs_queries.pending_send.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("does not answer")),
        "expected timeout toast, got {:?}",
        app.toast
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Closing Keys from `Status` cancels an in-flight `DefaultExportPath`, so
/// reopening Keys and receiving the late reply keeps the popup in `Status`. Also verifies
/// Keys busy states (`Checking path…`) and 2 s timeout errors on hung mounts.
#[tokio::test]
async fn keys_close_from_status_cancels_default_export_and_timeout_reports_error() {
    let dir = temp_dir("keys-l2-m3");
    let existing_file = dir.join("backup.txt");
    std::fs::write(&existing_file, b"key data").unwrap();

    let (mut app, mut cmds) = live_app();
    app.download_dir = dir.to_string_lossy().into_owned();
    app.open_modal(Modal::Keys(Box::default()));
    while cmds.try_recv().is_ok() {}

    // 1. Export -> Esc from Status -> reopen Keys -> late DefaultExportPath reply MUST NOT
    // jump into Export!
    app.keys_click(crate::devices::Click::Export);
    assert!(app.keys_fs_checking_default_export());
    let late_q = app.take_fs_queries().into_iter().next().unwrap();
    app.keys_click(crate::devices::Click::Cancel); // closes Keys from Status
    assert!(app.modal.is_none());
    assert!(!app.keys_fs_checking_default_export());
    app.open_modal(Modal::Keys(Box::default()));
    let late_reply = tokio::task::spawn_blocking(move || late_q.run())
        .await
        .unwrap();
    app.on_fs_reply(late_reply);
    assert!(
        matches!(
            &app.modal,
            Some(Modal::Keys(p)) if matches!(p.stage, KeysStage::Status)
        ),
        "late DefaultExportPath after closing from Status and reopening must stay in Status"
    );

    // 2. Normal Export open -> submit Export -> ExportStat hangs -> 2 s timeout shows error.
    app.keys_click(crate::devices::Click::Export);
    let q_def = app.take_fs_queries().into_iter().next().unwrap();
    let r_def = tokio::task::spawn_blocking(move || q_def.run())
        .await
        .unwrap();
    app.on_fs_reply(r_def);
    if let Some(Modal::Keys(p)) = &mut app.modal
        && let KeysStage::Export(form) = &mut p.stage
    {
        form.path = crate::lineedit::LineEdit::from(
            dir.join("new-export.txt").to_string_lossy().into_owned(),
        );
        form.passphrase.insert("correct-horse-battery");
        form.again.insert("correct-horse-battery");
    }
    app.keys_click(crate::devices::Click::Confirm);
    assert!(app.keys_fs_checking_export());
    // Pressing Confirm again while checking must NOT queue a second query.
    let qs = app.take_fs_queries();
    assert_eq!(qs.len(), 1);
    app.keys_click(crate::devices::Click::Confirm);
    assert!(app.take_fs_queries().is_empty());
    let started = app.fs_queries.export_stat.as_ref().unwrap().started_at;
    app.tick_fs_queries_at(started + FS_QUERY_TIMEOUT);
    assert!(!app.keys_fs_checking_export());
    let err = match &app.modal {
        Some(Modal::Keys(p)) => match &p.stage {
            KeysStage::Export(form) => form.error.clone(),
            _ => None,
        },
        _ => None,
    };
    assert!(
        err.as_deref()
            .is_some_and(|e| e.contains("does not answer")),
        "expected timeout error on Export form, got {err:?}"
    );

    // 3. Normal Import succeeds after off-thread ImportStat.
    app.keys_click(crate::devices::Click::Cancel);
    app.keys_click(crate::devices::Click::Import);
    if let Some(Modal::Keys(p)) = &mut app.modal
        && let KeysStage::Import(form) = &mut p.stage
    {
        form.path = crate::lineedit::LineEdit::from(existing_file.to_string_lossy().into_owned());
        form.passphrase.insert("passphrase");
    }
    app.keys_click(crate::devices::Click::Confirm);
    assert!(app.keys_fs_checking_import());
    let q_import = app.take_fs_queries().into_iter().next().unwrap();
    let r_import = tokio::task::spawn_blocking(move || q_import.run())
        .await
        .unwrap();
    app.on_fs_reply(r_import);
    let mut imported = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::Devices(DevicesCmd::ImportKeys { .. })) {
            imported = true;
        }
    }
    assert!(imported, "ImportKeys must fire after ImportStat succeeds");

    let _ = std::fs::remove_dir_all(&dir);
}

/// OwnProfile avatar field and RoomInfo Picture subview complete paths and
/// validate/decode avatars off the UI thread, drop stale replies, and time out cleanly.
#[tokio::test]
async fn own_profile_and_room_picture_path_fields_run_off_ui_thread() {
    let dir = temp_dir("m4-avatar");
    let png = dir.join("face.png");
    std::fs::write(&png, tiny_png_bytes()).unwrap();

    let (mut app, mut cmds) = live_app();
    while cmds.try_recv().is_ok() {}

    // 1. OwnProfile Tab completion runs off-thread with "Looking…" notice.
    let mut popup = OwnProfilePopup::new(Some("@alice:x".to_owned()), None);
    let prefix = format!("{}/fac", dir.display());
    popup.avatar_path.set(&prefix);
    popup.set_focus(OwnProfilePopup::AVATAR_PATH);
    app.open_modal(Modal::OwnProfile(popup));

    app.on_own_profile_key(KeyCode::Tab, KeyModifiers::NONE);
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert_eq!(form.avatar_path.as_str(), prefix);
        assert_eq!(form.notice.as_deref(), Some("Looking…"));
    } else {
        panic!("expected OwnProfile modal");
    }
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert!(
            form.avatar_path.as_str().ends_with("face.png"),
            "expected completed path, got {:?}",
            form.avatar_path.as_str()
        );
    }

    // 2. OwnProfile submit runs validate_avatar_path/prepare off-thread with busy notice.
    app.click_own_profile_slot(OwnProfilePopup::SET_AVATAR);
    assert!(
        cmds.try_recv().is_err(),
        "must not upload before off-thread prepare"
    );
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert_eq!(form.busy, Some("Checking picture…"));
    }
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    let mut set_own = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::SetOwnAvatar { .. }) {
            set_own = true;
        }
    }
    assert!(
        set_own,
        "SetOwnAvatar must fire after AvatarPrepare succeeds"
    );

    // 3. RoomInfo Picture subview Tab completion + submit run off-thread.
    let mut info = crate::manage::InfoPopup::new("!a:x", "Room A", crate::model::RoomKind::Room);
    info.details = Some(crate::matrix::RoomDetails {
        name: "Room A".to_owned(),
        settings_power: crate::matrix::RoomSettingsPower {
            can_avatar: true,
            ..Default::default()
        },
        ..crate::matrix::RoomDetails::default()
    });
    info.on_top = OnTop::Page(SettingSubview::Picture {
        path: crate::lineedit::LineEdit::from(prefix.clone()),
        focus: 0,
        error: None,
        notice: None,
        picked: None,
    });
    app.open_modal(Modal::RoomInfo(Box::new(info)));
    app.on_manage_key(KeyCode::Tab, KeyModifiers::NONE);
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    if let Some(Modal::RoomInfo(info)) = &app.modal
        && let Some(SettingSubview::Picture { path, .. }) = info.on_top.page()
    {
        assert!(path.as_str().ends_with("face.png"));
    } else {
        panic!("expected RoomInfo Picture subview");
    }

    // Submit room picture -> queues AvatarPrepare -> emits SetRoomAvatar.
    app.on_manage_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(cmds.try_recv().is_err());
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    let mut set_room = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::Manage(ManageCmd::SetRoomAvatar { .. })) {
            set_room = true;
        }
    }
    assert!(
        set_room,
        "SetRoomAvatar must fire after AvatarPrepare succeeds"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Pasting path-like text into the composer and opening an already-saved file both
/// run off the UI thread (while plain text pastes stay instant and synchronous).
#[tokio::test]
async fn paste_paths_and_open_saved_file_run_off_ui_thread() {
    let dir = temp_dir("l1-paste-open");
    let file_path = dir.join("report.pdf");
    std::fs::write(&file_path, b"%PDF-1.4").unwrap();

    let (mut app, mut cmds) = live_app();
    while cmds.try_recv().is_ok() {}

    // 1. Plain text paste never spawns an FsQuery.
    app.on_event(crate::input::InputEvent::Paste("hello world".to_owned()));
    assert!(app.take_fs_queries().is_empty());
    assert_eq!(app.composer.text(), "hello world");
    app.composer.take();

    // 2. Path-like paste of an existing file inserts text immediately and swaps
    // it for an attachment once the off-thread check confirms it is a local file.
    let pasted = file_path.display().to_string();
    app.on_event(crate::input::InputEvent::Paste(pasted.clone()));
    assert!(app.attachments().is_empty(), "must not stat synchronously");
    assert_eq!(app.composer.text(), pasted);
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    assert_eq!(app.attachments().len(), 1);
    assert!(app.composer.is_empty());

    // 3. pasting a non-existent path inserts immediately and typing right
    // after keeps BOTH the pasted path and the typed text (never dropped!).
    let missing = format!("{}/does-not-exist.txt", dir.display());
    app.on_event(crate::input::InputEvent::Paste(missing.clone()));
    assert_eq!(app.composer.text(), missing);
    app.composer.insert(" is broken");
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    assert_eq!(app.composer.text(), format!("{missing} is broken"));
    app.composer.take();

    // Two quick path pastes both stay in the composer (first is never discarded).
    let missing2 = format!("{}/also-missing.txt", dir.display());
    app.on_event(crate::input::InputEvent::Paste(missing.clone()));
    app.on_event(crate::input::InputEvent::Paste(format!(" {missing2}")));
    assert_eq!(app.composer.text(), format!("{missing} {missing2}"));
    let qs = app.take_fs_queries();
    for q in qs {
        app.on_fs_reply(FsReply::hung(q.id));
    }
    assert_eq!(app.composer.text(), format!("{missing} {missing2}"));
    app.composer.take();

    // 4. Opening a previously saved file stats `path.exists()` off-thread via CheckSavedFile.
    let att = Attachment {
        key: "mxc://x/abc".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            matrix_sdk::ruma::OwnedMxcUri::from("mxc://x/abc"),
        )),
        name: "report.pdf".to_owned(),
        size: Some(8),
        audio: None,
        mime: Some("application/pdf".to_owned()),
        gif_loop: false,
    };
    app.saved.insert(att.key.clone(), file_path.clone());
    app.save_file_for(att, true, "o");
    assert!(
        app.take_os_requests().is_empty(),
        "must not call path.exists() synchronously on the UI thread"
    );
    let q = app.take_fs_queries().into_iter().next().unwrap();
    let r = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(r);
    let reqs = app.take_os_requests();
    assert!(
        reqs.iter()
            .any(|req| matches!(req, crate::app::OsRequest::Open(p) if p.ends_with("report.pdf"))),
        "existing saved file must open after CheckSavedFile reply, got {reqs:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Non-vacuous privacy check while `FsQueryState` slots (`export_stat`, `pending_send`
/// with secret room ID and caption, `path_complete`, `avatar_prepare`, `saved_file`) AND the
/// `outbox` hold real sensitive paths/captions/IDs, plus `handle_failed_fs_query` coverage for
/// both `Failed` and `Busy`.
#[test]
fn privacy_debug_redacts_populated_slots_and_failed_or_busy_clears_every_slot() {
    let dir = temp_dir("l3-privacy-failed");
    let secret_file = dir.join("top-secret-payroll-2026.txt");
    std::fs::write(&secret_file, b"secret").unwrap();

    let (mut app, _cmds) = live_app();
    app.attach_files(vec![upload::check(&secret_file).unwrap()]);
    app.composer.set_text("confidential-salary-caption");
    assert!(app.send_attachments());

    app.open_modal(Modal::Keys(Box::default()));
    app.keys_click(crate::devices::Click::Export);
    // Populate export_stat directly in Export stage as well.
    app.fs_queries.export_stat = Some(PendingKeysStat {
        id: 777,
        started_at: Instant::now(),
        modal_gen: app.modal_gen,
        path: secret_file.clone(),
    });

    // Format Debug WHILE slots and outbox are populated with real secret paths/captions/IDs!
    let state_dbg = format!("{:?}", app.fs_queries);
    let outbox_dbg = format!("{:?}", app.fs_queries.outbox);
    for (label, dbg) in [("FsQueryState", &state_dbg), ("outbox", &outbox_dbg)] {
        assert!(
            !dbg.contains("top-secret-payroll-2026"),
            "{label} Debug leaked secret path: {dbg}"
        );
        assert!(
            !dbg.contains("confidential-salary-caption"),
            "{label} Debug leaked secret caption: {dbg}"
        );
        assert!(!dbg.contains("!a:x"), "{label} Debug leaked room ID: {dbg}");
    }
    assert!(
        state_dbg.contains("pending_send: true"),
        "sanity: pending_send must actually be populated during privacy assertion: {state_dbg}"
    );
    assert!(
        state_dbg.contains("export_stat: true"),
        "sanity: export_stat must actually be populated during privacy assertion: {state_dbg}"
    );
    assert!(
        !app.fs_queries.outbox.is_empty(),
        "sanity: outbox must actually be populated during privacy assertion"
    );

    // `Failed` reply clears matching slot and shows truthful toast.
    let send_id = app.fs_queries.pending_send.as_ref().unwrap().id;
    app.on_fs_reply(FsReply::failed(send_id));
    assert!(app.fs_queries.pending_send.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Could not check the attached files")),
        "got {:?}",
        app.toast
    );

    // `Busy` reply clears matching slot and shows truthful busy toast.
    let def_id = app.fs_queries.default_export.as_ref().unwrap().id;
    app.on_fs_reply(FsReply::busy(def_id));
    assert!(app.fs_queries.default_export.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("All disk checks are busy")),
        "got {:?}",
        app.toast
    );

    // `Hung` reply clears matching slot and shows hung-folder wording.
    app.fs_queries.upload_command = Some(PendingUploadCommand {
        id: 778,
        started_at: Instant::now(),
        composer_snapshot: "/upload /mnt/nas/file".to_owned(),
        scope: ("!a:x".to_owned(), None),
    });
    app.on_fs_reply(FsReply::hung(778));
    assert!(app.fs_queries.upload_command.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Still waiting on that folder")),
        "got {:?}",
        app.toast
    );

    // `Failed` on export_stat clears slot and notifies.
    app.on_fs_reply(FsReply::failed(777));
    assert!(app.fs_queries.export_stat.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

/// `AvatarPrepare` bounds open/stat to `FS_QUERY_TIMEOUT` (2 s) so a dead mount fails
/// fast with folder wording, and switches to `"Reading picture…"` with
/// `AVATAR_PREPARE_TIMEOUT` (30 s) once open/stat succeeds and its start is read.
#[test]
fn avatar_prepare_uses_short_stat_timeout_and_longer_decode_timeout() {
    // 1. Stuck during open/stat -> expires at 2 s with folder-not-answering error.
    let (mut app, _cmds) = live_app();
    let mut popup = OwnProfilePopup::new(Some("@alice:x".to_owned()), None);
    popup.avatar_path.set("/mnt/dead/big-48mp-photo.jpg");
    app.open_modal(Modal::OwnProfile(popup));

    app.click_own_profile_slot(OwnProfilePopup::SET_AVATAR);
    assert!(app.fs_queries.avatar_prepare.is_some());
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert_eq!(form.busy, Some("Checking picture…"));
    } else {
        panic!("expected OwnProfile modal");
    }
    let started = app.fs_queries.avatar_prepare.as_ref().unwrap().started_at;
    let _ = app.take_fs_queries();

    app.tick_fs_queries_at(started + FS_QUERY_TIMEOUT);
    assert!(
        app.fs_queries.avatar_prepare.is_none(),
        "open/stat hang must expire at FS_QUERY_TIMEOUT (2 s)"
    );
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert!(form.busy.is_none());
        assert_eq!(
            form.error.as_deref(),
            Some("That folder does not answer (a network mount?).")
        );
    } else {
        panic!("expected OwnProfile modal");
    }

    // 2. Once open/stat succeeds (`AvatarDecoding`), label becomes `"Reading picture…"`
    // and the read gets the full `AVATAR_PREPARE_TIMEOUT` (30 s).
    app.click_own_profile_slot(OwnProfilePopup::SET_AVATAR);
    let id = app.fs_queries.avatar_prepare.as_ref().unwrap().id;
    let _ = app.take_fs_queries();
    app.on_fs_reply(FsReply::avatar_decoding(id));
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert_eq!(form.busy, Some("Reading picture…"));
    } else {
        panic!("expected OwnProfile modal");
    }
    let decode_start = app
        .fs_queries
        .avatar_prepare
        .as_ref()
        .unwrap()
        .decoding_since
        .expect("decoding_since must be recorded");

    app.tick_fs_queries_at(decode_start + FS_QUERY_TIMEOUT + Duration::from_secs(1));
    assert!(
        app.fs_queries.avatar_prepare.is_some(),
        "image decode must not trip the 2 s open/stat timeout"
    );

    app.tick_fs_queries_at(decode_start + AVATAR_PREPARE_TIMEOUT);
    assert!(app.fs_queries.avatar_prepare.is_none());
    if let Some(Modal::OwnProfile(form)) = &app.modal {
        assert!(form.busy.is_none());
        assert_eq!(
            form.error.as_deref(),
            Some("Reading that picture is too slow.")
        );
    } else {
        panic!("expected OwnProfile modal");
    }
}

/// The avatar field's check of a large picture on disk reads its start only (the
/// worker reads and decodes the whole when it is sent): a picture whose type shows in
/// its first bytes passes although the rest would not decode, and this thread reads
/// little more than its first 64 KiB.
#[test]
fn the_avatar_field_checks_a_large_picture_by_its_start() {
    // `upload::AVATAR_SNIFF_BYTES`, private to its disk module.
    const SNIFF: u64 = 64 * 1024;
    // How many bytes this thread has read so far; Linux tells it per thread.
    fn read_so_far() -> Option<u64> {
        let io = std::fs::read_to_string("/proc/thread-self/io").ok()?;
        io.lines()
            .find_map(|line| line.strip_prefix("rchar:"))?
            .trim()
            .parse()
            .ok()
    }
    let dir =
        std::env::temp_dir().join(format!("matrix-rat-avatar-by-start-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A picture's start (the PNG signature and its header chunk), then 4 MiB that no
    // decoder reads as its pixels.
    let mut picture = crate::upload::tests::png(64, 48);
    picture.truncate(33);
    picture.resize(4 * 1024 * 1024, 0);
    let path = dir.join("me.png");
    std::fs::write(&path, &picture).unwrap();

    let opened = std::cell::Cell::new(false);
    let before = read_so_far();
    let reply = FsQuery {
        id: 7,
        kind: FsQueryKind::AvatarPrepare {
            target: PathFieldTarget::OwnAvatar,
            raw: path.display().to_string(),
            limit: Some(16 * 1024 * 1024),
        },
    }
    .run_with_hooks(|_| opened.set(true), &|_| {}, &|_| true);
    let after = read_so_far();

    assert!(opened.get());
    match reply.kind {
        FsReplyKind::AvatarPrepare { result, .. } => {
            assert_eq!(result, Ok(path.clone()));
        }
        _ => panic!("expected the avatar check's answer"),
    }
    match before.zip(after) {
        Some((before, after)) => assert!(
            after - before <= SNIFF + 16 * 1024,
            "the check read {} bytes",
            after - before
        ),
        None => eprintln!("skipped the count: without /proc this thread's reads are not told"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture whose earlier read still runs is refused with its own words in the
/// form, which say what frees it.
#[test]
fn an_avatar_refused_while_its_file_is_still_read_says_so_in_the_form() {
    let (mut app, mut cmds) = live_app();
    while cmds.try_recv().is_ok() {}
    let mut popup = OwnProfilePopup::new(Some("@alice:x".to_owned()), None);
    popup.avatar_path.set("/mnt/slow-share/photos/me.jpg");
    app.open_modal(Modal::OwnProfile(popup));
    app.click_own_profile_slot(OwnProfilePopup::SET_AVATAR);
    let query = app.take_fs_queries().into_iter().next().unwrap();

    app.on_fs_reply(FsReply::still_reading(query.id));

    let Some(Modal::OwnProfile(form)) = &app.modal else {
        panic!("expected the profile form");
    };
    assert_eq!(form.busy, None);
    assert_eq!(
        form.error.as_deref(),
        Some("Still reading that file; try again later or restart.")
    );
    assert!(
        cmds.try_recv().is_err(),
        "nothing is sent for a refused picture"
    );
}

/// Dropped-path paste keeps the pasted text intact and shows a visible toast on
/// Hung, Busy, and timeout so the user knows why the file was not attached.
#[test]
fn paste_paths_toasts_on_hung_busy_and_timeout_while_keeping_text() {
    for case in ["hung", "busy", "timeout"] {
        let (mut app, _cmds) = live_app();
        let raw = "/mnt/dead/report.pdf";
        app.on_event(crate::input::InputEvent::Paste(raw.to_owned()));
        assert_eq!(app.composer.text(), raw);
        let pending = app
            .fs_queries
            .paste_paths
            .as_ref()
            .expect("path-like paste queues PastePaths");
        let id = pending.id;
        let started = pending.started_at;
        let _ = app.take_fs_queries();

        match case {
            "hung" => app.on_fs_reply(FsReply::hung(id)),
            "busy" => app.on_fs_reply(FsReply::busy(id)),
            "timeout" => app.tick_fs_queries_at(started + FS_QUERY_TIMEOUT),
            _ => unreachable!(),
        }
        assert!(app.fs_queries.paste_paths.is_none());
        assert_eq!(
            app.composer.text(),
            raw,
            "pasted text must stay intact on {case}"
        );
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Could not check the dropped file; kept as text"),
            "expected drop-check toast on {case}"
        );
    }
}

/// Back-pagination prepending older messages while `SendAttachmentsCheck` is
/// in flight remaps `ComposeMode::Reply(index)` to a new index pointing at the SAME
/// event ID — the send MUST still proceed instead of spuriously aborting!
#[tokio::test]
async fn send_attachments_allows_reply_index_remap_for_same_event_id() {
    let dir = temp_dir("n8-reply-remap");
    let file_path = dir.join("doc.txt");
    std::fs::write(&file_path, b"payload").unwrap();

    let (mut app, mut cmds) = live_app();
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation: 1,
        messages: vec![crate::model::Message {
            id: "$target".to_owned(),
            item: Some(crate::model::ItemRef::Event("$target".to_owned())),
            sender: "@bob:x".to_owned(),
            body: "target".to_owned(),
            ..crate::model::Message::default()
        }],
        reached_start: false,
        detached: None,
    });
    app.timeline.selected = Some(0);
    app.perform(crate::action::Action::Reply);
    assert_eq!(app.compose_mode, ComposeMode::Reply(0));
    app.attach_files(vec![upload::check(&file_path).unwrap()]);
    while cmds.try_recv().is_ok() {}

    assert!(app.send_attachments());
    let q = app.take_fs_queries().into_iter().next().unwrap();

    // Simulate back-pagination prepending an older message: `$target` shifts from 0 -> 1.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation: 1,
        messages: vec![
            crate::model::Message {
                id: "$older".to_owned(),
                item: Some(crate::model::ItemRef::Event("$older".to_owned())),
                sender: "@bob:x".to_owned(),
                body: "older".to_owned(),
                ..crate::model::Message::default()
            },
            crate::model::Message {
                id: "$target".to_owned(),
                item: Some(crate::model::ItemRef::Event("$target".to_owned())),
                sender: "@bob:x".to_owned(),
                body: "target".to_owned(),
                ..crate::model::Message::default()
            },
        ],
        reached_start: false,
        detached: None,
    });
    assert_eq!(app.compose_mode, ComposeMode::Reply(1));

    let reply = tokio::task::spawn_blocking(move || q.run()).await.unwrap();
    app.on_fs_reply(reply);

    let mut sent_reply_to = None;
    while let Ok(cmd) = cmds.try_recv() {
        if let MatrixCmd::SendFiles { reply_to, .. } = cmd {
            sent_reply_to = reply_to;
        }
    }
    assert_eq!(
        sent_reply_to.as_deref(),
        Some("$target"),
        "SendFiles must proceed when Reply(0) remapped to Reply(1) for the same event ID (N8)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
