//! Questions that are answered, in time or when nobody waits any more: for `/upload`, a message's
//! files, the keys, the pictures, pasted paths and a saved file.

use super::*;
use crate::app::ComposeMode;
use crate::app::fs_query::FS_QUERY_TIMEOUT;
use crate::app::fs_query::tests::{live_app, temp_dir, tiny_png_bytes};
use crate::devices::KeysStage;
use crate::input::{KeyCode, KeyModifiers};
use crate::manage::{OnTop, SettingSubview};
use crate::matrix::{DevicesCmd, ManageCmd, MatrixCmd, MatrixEvent};
use crate::model::Attachment;
use crate::people::OwnProfilePopup;
use crate::upload;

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
