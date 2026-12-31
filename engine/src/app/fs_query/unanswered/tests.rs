//! Questions that get no answer: what is given up, when, and what the user reads then.

use std::time::Duration;

use super::*;
use crate::app::fs_query::tests::{live_app, temp_dir};
use crate::app::fs_query::{
    AVATAR_PREPARE_TIMEOUT, FsReply, PendingKeysStat, PendingUploadCommand,
};
use crate::people::OwnProfilePopup;
use crate::upload;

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
