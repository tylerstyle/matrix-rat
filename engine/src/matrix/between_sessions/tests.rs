use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::{
    ErrorRetryAction, FenceOutcome, RESTARTING, RESTARTS, refuse_command_during_restart,
    wait_client_drop_fence, wait_session_error_retry,
};
use crate::matrix::{
    BigUploadCmd, CollectCmd, CollectEvent, MatrixCmd, MatrixEvent, SecretStoreMode, WaitingFile,
    WorkerOptions,
};
use crate::picture_metadata::Metadata;

/// `MatrixCmd::Logout` preempts the 5 s backoff immediately, AND
/// user-intent commands (`Send`, `SendFiles`, `Recover`, `SaveFile`, `InThread(Send)`)
/// arriving during backoff receive explicit failure events instead of being dropped.
#[tokio::test]
async fn error_backoff_handles_logout_and_refuses_queued_commands() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::SearchHistory { enabled: true }).unwrap();
    tx.send(MatrixCmd::Send {
        room_id: "!a:x".to_owned(),
        message: crate::format::Outgoing::Text {
            plain: "hi".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 3,
    })
    .unwrap();
    tx.send(MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 9,
        room_id: "!a:x".to_owned(),
        files: Vec::new(),
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    })
    .unwrap();
    tx.send(MatrixCmd::Recover {
        key: zeroize::Zeroizing::new("secret-key".to_owned()),
    })
    .unwrap();
    tx.send(MatrixCmd::Paginate {
        room_id: "!a:x".to_owned(),
        generation: 42,
    })
    .unwrap();
    tx.send(MatrixCmd::PaginateForwards {
        room_id: "!a:x".to_owned(),
        generation: 43,
    })
    .unwrap();
    tx.send(MatrixCmd::Logout).unwrap();

    let started = crate::time::Instant::now();
    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Logout);
    assert!(search_history);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Logout must preempt the 5 s retry delay immediately"
    );

    let mut refused_send = false;
    let mut refused_files = false;
    let mut refused_recover = false;
    let mut refused_paginate = false;
    let mut refused_newer_page = false;
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            MatrixEvent::TextNotSent { send: 3, .. } => refused_send = true,
            MatrixEvent::FilesNotSent { send: 9, .. } => refused_files = true,
            MatrixEvent::RecoverResult(Err(_)) => refused_recover = true,
            MatrixEvent::PaginateFailed {
                generation: 42,
                newer: false,
            } => refused_paginate = true,
            MatrixEvent::PaginateFailed {
                generation: 43,
                newer: true,
            } => refused_newer_page = true,
            _ => {}
        }
    }
    assert!(
        refused_send,
        "Send during backoff must emit TextNotSent, so its text goes back"
    );
    assert!(
        refused_files,
        "SendFiles during backoff must emit FilesNotSent"
    );
    assert!(
        refused_recover,
        "Recover during backoff must emit RecoverResult(Err)"
    );
    assert!(
        refused_paginate,
        "Paginate during backoff must emit PaginateFailed"
    );
    assert!(
        refused_newer_page,
        "PaginateForwards during backoff is a failed page of newer messages, not the end"
    );
}

/// A nudge of the sync that comes while the session starts again (the window back in
/// focus, a wake) is dropped without a word: the new session's sync starts anyway,
/// and a toast about it would be noise.
#[tokio::test]
async fn a_nudge_while_the_session_starts_again_is_dropped_without_a_word() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::NudgeSyncAfterFocus).unwrap();
    tx.send(MatrixCmd::NudgeSync).unwrap();
    tx.send(MatrixCmd::Logout).unwrap();
    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Logout);
    assert!(
        events_rx.try_recv().is_err(),
        "a nudge during the restart is told nothing"
    );
}

/// After a session failed, the worker waits a moment before it tries again: a message
/// or files handed over meanwhile have no session to go in either, and are answered
/// at once as not sent, so that they go back to their conversation. A shutdown ends
/// the wait. Before, they were dropped there without a word.
#[tokio::test]
async fn a_message_while_a_failed_session_waits_to_be_tried_again_is_answered_as_not_sent() {
    let (commands, mut receiver) = unbounded_channel();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let mut options = WorkerOptions::agent(SecretStoreMode::File);
    let history = options.search_history;
    commands
        .send(MatrixCmd::Send {
            send: 5,
            room_id: "!room:localhost".into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        })
        .unwrap();
    commands
        .send(MatrixCmd::SearchHistory { enabled: !history })
        .unwrap();
    let pause = Duration::from_millis(100);
    assert!(matches!(
        wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause).await,
        ErrorRetryAction::Retry
    ));
    match answers.try_recv() {
        Ok(MatrixEvent::TextNotSent { send, reason }) => {
            assert_eq!((send, reason.as_str()), (5, RESTARTING));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(options.search_history, !history);

    commands.send(MatrixCmd::Shutdown).unwrap();
    let pause = Duration::from_secs(600);
    assert!(matches!(
        wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause).await,
        ErrorRetryAction::Shutdown
    ));
}

/// What the app notes of big uploads is let go without a word while a session
/// restarts: the page says it again in full when it resumes
/// (`App::renote_big_uploads`), and a start begins with no notes.
#[test]
fn notes_of_big_uploads_while_a_session_restarts_are_left_to_the_next_resume_or_start() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    for command in [
        BigUploadCmd::Waiting {
            room_id: "!room:localhost".into(),
            files: vec![WaitingFile {
                upload: 5,
                name: "film.mp4".into(),
                size: 9,
            }],
        },
        BigUploadCmd::Forget { uploads: vec![5] },
        BigUploadCmd::Told,
        BigUploadCmd::Keep { uploads: vec![5] },
    ] {
        refuse_command_during_restart(MatrixCmd::BigUpload(command), &events);
    }
    assert!(answers.try_recv().is_err());
}

/// It is not shown as ended before the server says so, and the app has said that it ends it.
#[test]
fn the_end_of_a_poll_is_refused_with_a_word_while_a_session_restarts() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let command = MatrixCmd::EndPoll {
        room_id: "!room:localhost".into(),
        poll_event_id: "$poll".into(),
        number: None,
    };
    refuse_command_during_restart(command, &events);
    match answers.try_recv() {
        Ok(MatrixEvent::ActionFailed(why)) => {
            assert_eq!(why, "Could not end poll: the connection restarts");
        }
        other => panic!("{other:?}"),
    }
}

/// Whatever is refused while a session starts again gives the same reason, so the
/// toasts read alike. (The archive's stands after what could not be done.)
#[test]
fn commands_refused_while_a_session_restarts_give_one_reason() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    refuse_command_during_restart(
        MatrixCmd::Send {
            send: 1,
            room_id: "!room:localhost".into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        },
        &events,
    );
    refuse_command_during_restart(
        MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 2,
            room_id: "!room:localhost".into(),
            files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        },
        &events,
    );
    refuse_command_during_restart(
        MatrixCmd::Collect(CollectCmd::Archive {
            request: 3,
            room_id: "!room:localhost".into(),
            span: crate::collect::Span::Days(7),
            to: crate::files::SaveTo::Dir("/nowhere".into()),
            room_name: "Plans".into(),
            file_name: "Plans.md".into(),
        }),
        &events,
    );
    let mut reasons = Vec::new();
    while let Ok(answer) = answers.try_recv() {
        reasons.push(match answer {
            MatrixEvent::TextNotSent { reason, .. } | MatrixEvent::FilesNotSent { reason, .. } => {
                reason
            }
            MatrixEvent::Collect(CollectEvent::Archived {
                result: Err(reason),
                ..
            }) => reason,
            other => panic!("{other:?}"),
        });
    }
    assert_eq!(reasons, [RESTARTING, RESTARTING, RESTARTS]);
}

/// "Could not load the server's thread list: Connection is restarting" began a second sentence after
/// the colon.
#[test]
fn a_refusal_that_is_told_after_a_colon_goes_on_from_there() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    for command in crate::matrix::every_command() {
        refuse_command_during_restart(command, &events);
    }
    let mut told = std::collections::BTreeSet::new();
    while let Ok(answer) = answers.try_recv() {
        let (kind, reason) = match answer {
            MatrixEvent::ThreadsFailed { why, .. } => ("threads", why),
            MatrixEvent::ReportResult(Err(why)) => ("report", why),
            MatrixEvent::IgnoreResult {
                result: Err(why), ..
            } => ("ignore", why),
            MatrixEvent::FileSaved {
                result: Err(why), ..
            } => ("save", why),
            MatrixEvent::AudioFetched {
                result: Err(why), ..
            } => ("play", why),
            MatrixEvent::DecryptionRetried {
                result: Err(why), ..
            } => ("decrypt", why),
            MatrixEvent::Collect(CollectEvent::Archived {
                result: Err(why), ..
            }) => ("archive", why),
            _ => continue,
        };
        assert_eq!(reason, "the connection restarts", "{kind}");
        told.insert(kind);
    }
    assert_eq!(told.len(), 7, "{told:?}");
}

/// `wait_client_drop_fence` honors `Shutdown` and `Logout`
/// immediately while waiting on a stuck `Client`, refuses non-control commands visibly,
/// and returns `FenceOutcome::TimedOut` when the `Client` stays alive past the bound.
#[tokio::test]
async fn worker_side_a4_4_fence_honors_shutdown_logout_and_times_out() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;

    // 1. Shutdown preempts the 3 s fence immediately while refusing a queued Send first.
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    tx.send(MatrixCmd::Send {
        room_id: "!a:x".to_owned(),
        message: crate::format::Outgoing::Text {
            plain: "during fence".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 7,
    })
    .unwrap();
    tx.send(MatrixCmd::Shutdown).unwrap();
    let started = crate::time::Instant::now();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Shutdown);
    assert!(started.elapsed() < Duration::from_secs(1));
    // Answered as not sent, so that its text goes back to its conversation.
    assert!(matches!(
        events_rx.try_recv(),
        Ok(MatrixEvent::TextNotSent { send: 7, .. })
    ));

    // 2. Logout preempts the fence immediately.
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    tx.send(MatrixCmd::Logout).unwrap();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Logout);

    // 3. Client staying alive past timeout returns TimedOut.
    let (_tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_millis(60),
    )
    .await;
    assert_eq!(out, FenceOutcome::TimedOut);

    // 4. Dropped Client returns Dropped immediately.
    let out = wait_client_drop_fence(
        || false,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Dropped);
}

#[tokio::test]
async fn error_backoff_refuses_collect_archive_with_typed_archived_error() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 42,
        room_id: "!a:x".to_owned(),
        span: crate::collect::Span::Everything,
        to: crate::files::SaveTo::Download,
        room_name: "Room A".to_owned(),
        file_name: "room-a.md".to_owned(),
    }))
    .unwrap();
    tx.send(MatrixCmd::Shutdown).unwrap();

    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Shutdown);
    assert!(matches!(
        events_rx.try_recv(),
        Ok(MatrixEvent::Collect(CollectEvent::Archived {
            request: 42,
            result: Err(_),
        }))
    ));
}
