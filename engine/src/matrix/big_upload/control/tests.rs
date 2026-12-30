use super::{Control, Step};
use crate::matrix::big_upload::BigUploadState;

/// Each upload's step decides what a cancel does, whichever of the task and the
/// cancel comes first: before the message is handed to the send queue the upload
/// stops and nothing is sent (its task queues nothing and says nothing more); while
/// it is being handed over, the task answers once it is in the queue (sent) or could
/// not be (not sent); once queued, the answer is that it was sent.
#[test]
fn a_cancel_stops_an_upload_only_before_its_message_is_queued() {
    let uploading = Control::default();
    assert_eq!(uploading.cancel(), Some(false));
    assert!(!uploading.begin_queueing(), "queued after a cancel");
    assert_eq!(uploading.end(Err("cancelled".into())), None);

    let crossed = Control::default();
    assert!(crossed.begin_queueing());
    assert_eq!(crossed.cancel(), None);
    assert_eq!(
        crossed.end(Ok(())),
        Some(BigUploadState::Cancelled { sent: true })
    );
    assert_eq!(crossed.step(), Step::Ended);

    let refused = Control::default();
    assert!(refused.begin_queueing());
    assert_eq!(refused.cancel(), None);
    assert_eq!(
        refused.end(Err("the message about it could not be queued".into())),
        Some(BigUploadState::Cancelled { sent: false })
    );

    let queued = Control::default();
    assert!(queued.begin_queueing());
    assert_eq!(queued.end(Ok(())), Some(BigUploadState::Sent));
    assert_eq!(queued.step(), Step::Queued);
    assert_eq!(queued.cancel(), Some(true));

    let failed = Control::default();
    assert_eq!(
        failed.end(Err("too large for the server".into())),
        Some(BigUploadState::Failed("too large for the server".into()))
    );
    assert_eq!(failed.cancel(), Some(false));
}
