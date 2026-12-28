//! The same for a big file, which goes around the queue, and only the message about it into it.
//! It is told once in the session, and once more at the next start: an upload that did not end is
//! noted in the store.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::files::PickedFile;
use crate::matrix::big_upload::take_interrupted;
use crate::matrix::late_members::LateMembers;
use crate::matrix::{BigUploadCmd, BigUploadState, MatrixHandle, Unfenced};
use crate::picture_metadata::Metadata;

/// What became of the file.
#[derive(Debug)]
struct Ended {
    /// As the worker said it.
    said: Option<BigUploadState>,
    /// As the next start finds it noted: whether it may have been sent.
    noted: Option<bool>,
    sent: bool,
}

fn begins() -> MatrixCmd {
    MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 1,
        attempt: 1,
        room_id: ROOM.to_owned(),
        file: PickedFile::from_bytes("big.pdf", "application/pdf", vec![7; 5_000]),
        caption: None,
        reply_to: None,
    })
}

fn hears_the_end(events: &mut MatrixEventRx, said: &mut Option<BigUploadState>) {
    while let Ok(event) = events.try_recv() {
        if let MatrixEvent::BigUpload(update) = event
            && !matches!(update.state, BigUploadState::Uploading { .. })
        {
            assert_eq!(*said, None, "it is told once");
            *said = Some(update.state);
        }
    }
}

/// The session ends, or the worker crashes, after `pieces` pieces of work of the store on the
/// message about the file. The store is stuck then, and goes on when all is over.
async fn stopped_after(pieces: usize, crash: bool, root: &Path) -> Ended {
    let limits = Limits {
        stop: Duration::from_millis(100),
        ..Limits::default()
    };
    let (mut stage, _asked) = opened(root, limits).await;
    // The message waits until the file is with the server.
    let (handle, _commands) = MatrixHandle::for_test();
    let lanes = &mut stage.timelines.lanes;
    lanes.set_late_members(LateMembers::fenced_by(handle.fenced.clone()));
    lanes.set_unfenced(Unfenced::of(&handle.fence_is_up));
    handle.arm_write_fence();
    stage.timelines.handle_in_session(begins()).await;
    let uploaded = async {
        let upload = |request: &fake::Request| request.path.ends_with("/upload");
        while !stage.server.requests().iter().any(upload) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let uploaded = tokio::time::timeout(Duration::from_secs(20), uploaded).await;
    uploaded.expect("the file is uploaded");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut store = Held::begin().await;
    handle.disarm_write_fence();
    others_go_on().await;
    for _ in 0..pieces {
        store.one().await;
    }

    let mut said = None;
    hears_the_end(&mut stage.events, &mut said);
    let Stage {
        server,
        taken,
        mut timelines,
        mut events,
        ..
    } = stage;
    if crash {
        let answers = timelines.events.clone();
        drop(timelines);
        until_answers_given(&answers).await;
    } else {
        timelines.stop().await;
    }
    store.end().await;
    hears_the_end(&mut events, &mut said);

    let next = fake::client_with_databases(&server, &root.join("stores")).await;
    let (noted, _) = take_interrupted(&next, &AtomicBool::default()).await;
    let went = went_after(next, &taken).await;
    Ended {
        said,
        noted: noted.first().map(|cut| cut.maybe_sent),
        sent: went.iter().any(|body| body.contains("big.pdf")),
    }
}

#[test]
fn a_big_file_that_may_have_been_sent_is_not_said_to_be_not_sent() {
    for crash in [false, true] {
        let mut all = Vec::new();
        for pieces in 0..MOST {
            let root = folder("big-file");
            let ended = with_a_slow_store(stopped_after(pieces, crash, &root));
            let _ = std::fs::remove_dir_all(&root);
            all.push(ended);
            if all.last().unwrap().said == Some(BigUploadState::Sent) {
                break;
            }
        }
        eprintln!("crash {crash}: {all:#?}");
        for ended in &all {
            match (&ended.said, ended.sent) {
                (Some(BigUploadState::Sent), sent) => assert!(sent),
                (Some(BigUploadState::Unsure), true) => assert_eq!(ended.noted, Some(true)),
                (Some(BigUploadState::Unsure), false) => {}
                (_, sent) => assert!(!sent, "{ended:?}"),
            }
        }
        let unsure = |ended: &&Ended| ended.said == Some(BigUploadState::Unsure);
        let sent = |ended: &Ended| ended.sent;
        assert!(all.iter().filter(unsure).any(sent), "{all:?}");
    }
}
