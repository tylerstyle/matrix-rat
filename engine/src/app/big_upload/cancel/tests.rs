use crate::action::Action;
use crate::app::big_upload::tests::{
    big, cancels, commands, connected, key, label, open, small, stand_in, starts, toast, update,
};
use crate::input::KeyCode;
use crate::matrix::{BigUploadCmd, BigUploadState, MatrixCmd};

/// A picture whose metadata the worker could not remove waits on its stand-in; tried
/// again after the setting was turned off it goes as it is. Files that waited behind it
/// go as the setting is when their turn comes.
#[test]
fn an_upload_tried_again_goes_as_the_setting_is_then() {
    use crate::picture_metadata::Metadata;

    let (mut app, mut receiver) = connected();
    let setting = Action::Setting(crate::modal::Setting::RemovePictureMetadata);
    app.perform(setting);
    app.on_files(vec![big("photo.jpg"), small("notes.txt")]);
    commands(&mut receiver);
    key(&mut app, KeyCode::Enter);
    let started = |sent: &[MatrixCmd]| {
        sent.iter().find_map(|command| match command {
            MatrixCmd::BigUpload(BigUploadCmd::Start {
                metadata, attempt, ..
            }) => Some((*attempt, *metadata)),
            _ => None,
        })
    };
    let sent = commands(&mut receiver);
    assert_eq!(started(&sent), Some((1, Metadata::Remove)));
    let reason = crate::upload::picture_stays(crate::upload::METADATA_STAYS);
    app.on_matrix(update(1, 1, BigUploadState::Failed(reason)));
    let of_send = |sent: &[MatrixCmd]| {
        sent.iter().find_map(|command| match command {
            MatrixCmd::SendFiles { metadata, .. } => Some(*metadata),
            _ => None,
        })
    };
    let mut sent = commands(&mut receiver);
    app.perform(setting);
    let at = (0..app.messages().len())
        .find(|at| app.big_upload_at(*at).is_some())
        .expect("its stand-in");
    assert!(app.retry_big_upload_at(at));
    sent.extend(commands(&mut receiver));
    assert_eq!(started(&sent), Some((2, Metadata::Keep)));
    app.on_matrix(update(1, 2, BigUploadState::Sent));
    // (They go when the upload before them is settled, which a failed one is too.)
    assert_eq!(
        (of_send(&sent), of_send(&commands(&mut receiver))),
        (Some(Metadata::Remove), None)
    );
}

/// A failed upload waits on its stand-in, saying why and what a reload does; the
/// reply key tries it again (a new attempt, with the same file), and what the first
/// attempt says late is dropped. Del discards a failed one.
#[test]
fn a_failed_upload_is_tried_again_or_discarded() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    let file = |sent: &[MatrixCmd]| {
        sent.iter().find_map(|command| match command {
            MatrixCmd::BigUpload(BigUploadCmd::Start { file, .. }) => Some(file.clone()),
            _ => None,
        })
    };
    let first = file(&commands(&mut receiver)).expect("a start");
    app.on_matrix(update(
        1,
        1,
        BigUploadState::Failed("too large for the server".into()),
    ));
    assert_eq!(
        label(&app, 1),
        "✕ not sent: too large for the server; try again while this page is open; \
         after a reload, attach the file again"
    );
    assert!(
        !app.sends_out(),
        "nothing is lost by leaving now but the file"
    );
    assert!(app.upload_progress().is_none());

    let at = app.messages().len() - 1;
    app.timeline.selected = Some(at);
    assert!(app.selected_failed());
    app.perform(Action::Reply);
    let sent = commands(&mut receiver);
    assert_eq!(starts(&sent), [(1, 2, "!a".to_owned(), None, false, None)]);
    // The same file the page holds: nothing is picked again.
    assert_eq!(file(&sent), Some(first));
    assert_eq!(label(&app, 1), "◌ encrypting…");
    // The first attempt's late words change nothing.
    app.on_matrix(update(1, 1, BigUploadState::Failed("late".into())));
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert_eq!(label(&app, 1), "◌ encrypting…");
    // Failed again, then discarded: gone, and the worker is told, so that it no
    // longer has it as under way (the next start would tell of it as cut off).
    app.on_matrix(update(
        1,
        2,
        BigUploadState::Failed("the server could not be reached".into()),
    ));
    app.timeline.selected = Some(app.messages().len() - 1);
    app.perform(Action::Delete);
    assert!(stand_in(&app, 1).is_none());
    assert_eq!(cancels(&commands(&mut receiver)), [1]);
}

/// Del on a running upload's stand-in cancels it: the stand-in goes at once, the
/// worker stops the upload and answers that nothing was sent, which is said then;
/// what it says of the upload in between is dropped.
#[test]
fn a_running_upload_is_cancelled_and_nothing_is_sent() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(
        1,
        1,
        BigUploadState::Uploading {
            sent: 10,
            total: 100,
        },
    ));
    app.timeline.selected = Some(app.messages().len() - 1);
    assert!(app.selected_big_upload_running());
    app.perform(Action::Delete);
    assert_eq!(cancels(&commands(&mut receiver)), [1]);
    assert!(stand_in(&app, 1).is_none());
    assert!(!app.sends_out());
    assert!(app.upload_progress().is_none());
    assert!(
        !toast(&app).contains("nothing was sent"),
        "said before the worker answers"
    );
    app.on_matrix(update(
        1,
        1,
        BigUploadState::Uploading {
            sent: 20,
            total: 100,
        },
    ));
    assert!(stand_in(&app, 1).is_none());
    app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
    assert_eq!(toast(&app), "film.mp4: upload cancelled, nothing was sent");
    assert_eq!(
        format!("{:?}", app.big_uploads),
        "BigUploads { list: [], deferred: [], read_now: 0, asked: 0, not_lost: 0, next: 1, \
         interrupted: 0 }"
    );
}

/// A cancel that crossed the end of the upload (its message was in the send queue
/// already, and goes out) never says that nothing was sent: the worker's answer
/// says it was, and so does the app.
#[test]
fn a_cancel_too_late_to_stop_the_file_says_it_was_sent() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.timeline.selected = Some(app.messages().len() - 1);
    app.perform(Action::Delete);
    assert_eq!(cancels(&commands(&mut receiver)), [1]);
    // The worker's news that it went, sent before the cancel reached it.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert!(!toast(&app).contains("nothing was sent"), "{}", toast(&app));
    app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: true }));
    assert_eq!(
        toast(&app),
        "film.mp4: the file had finished uploading; it was sent"
    );
    assert!(stand_in(&app, 1).is_none());
    assert!(!app.big_uploads.running());
    // A late word of it changes nothing.
    app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
    assert_eq!(
        toast(&app),
        "film.mp4: the file had finished uploading; it was sent"
    );
}

/// A room that is left takes its uploads with it: they stop, and nothing is sent.
#[test]
fn a_room_that_is_gone_stops_its_uploads() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.forget_big_uploads("!a");
    assert_eq!(cancels(&commands(&mut receiver)), [1]);
    assert!(!app.big_uploads.running());
}

/// A failed upload that goes with its room, or that fails once its room is gone, is
/// put away in the worker too: else the worker keeps it as under way, and the next
/// start tells of it as cut off.
#[test]
fn a_failed_upload_gone_with_its_room_is_put_away_in_the_worker_too() {
    // Failed, then its room is left.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
    commands(&mut receiver);
    app.forget_big_uploads("!a");
    assert_eq!(cancels(&commands(&mut receiver)), [1]);

    // Failing once its room is gone.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    open(&mut app, "!b");
    app.rooms.remove(0);
    app.active = 0;
    commands(&mut receiver);
    app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
    assert!(
        toast(&app).contains("film.mp4 was not sent"),
        "{}",
        toast(&app)
    );
    assert_eq!(cancels(&commands(&mut receiver)), [1]);
    assert!(!app.big_uploads.running());
}
