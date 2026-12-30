use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use matrix_sdk::Client;

use super::left::left_in;
use super::{
    MAX_NOTE_BYTES, MAX_NOTED, MAX_NOTED_NAME, MAX_NOTED_NAME_BYTES, Noted, UNDER_WAY, UNTOLD,
    UnderWay, encode, noted_name, read_note, take_interrupted,
};
use crate::matrix::big_upload::{BigUploadState, BigUploads, Control, Running, WaitingFile};
use crate::matrix::lanes::Rest;

/// A note whose write was cut short (its task stopped at the end of a session while
/// the browser's store read before writing; here, as the fence holds it back) is
/// written whole when the end of the session forgets the upload again: one whose
/// message is in the send queue is not told as cut off at the next start. Before,
/// that forget found nothing left to change, and wrote nothing.
#[tokio::test]
async fn a_note_whose_write_the_end_of_a_session_cut_short_is_written_whole() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(false));
    uploads.set_write_fence(Arc::clone(&fence));
    uploads
        .under_way
        .note(Noted {
            upload: 1,
            room_id: "!room:localhost".into(),
            name: "1.mp4".into(),
            size: 1,
            waiting: false,
            handed: false,
        })
        .await;
    // The task's forget, gone from memory but not from the store.
    fence.store(true, Ordering::SeqCst);
    uploads.under_way.forget(1).await;
    fence.store(false, Ordering::SeqCst);
    let in_store: Vec<String> = read_note(&client, UNDER_WAY)
        .await
        .0
        .into_iter()
        .map(|noted| noted.name)
        .collect();
    assert_eq!(in_store, ["1.mp4"]);
    // Its message is in the send queue.
    let control = Arc::new(Control::default());
    assert!(control.begin_queueing());
    assert_eq!(control.end(Ok(())), Some(BigUploadState::Sent));
    let task = uploads.tasks.spawn(std::future::pending::<()>());
    uploads.running.insert(
        1,
        Running {
            attempt: 1,
            task,
            control,
            rest: Rest::of(1),
        },
    );
    uploads.stop().await;
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, Vec::<String>::new());
}

/// What is told of an upload cut off names its file as it is shown anywhere: its
/// own name only, without control characters, of a bounded length, "file" if it has
/// none. Before, the name was told as the browser gave it, path and all.
#[tokio::test]
async fn a_cut_off_upload_is_told_under_a_clean_name() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let noted = |upload: u64, name: String| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name,
        size: 5,
        waiting: false,
        handed: false,
    };
    // As an earlier version noted them.
    let all = [
        noted(1, "../../dir/clip\u{7}.pdf".into()),
        noted(2, " .. ".into()),
        noted(3, "x".repeat(500)),
    ];
    client
        .state_store()
        .set_custom_value(UNDER_WAY, encode(&all, 0))
        .await
        .unwrap();
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told[..2], ["clip.pdf", "file"]);
    assert_eq!(crate::text::width(&told[2]), MAX_NOTED_NAME);
    assert!(told[2].ends_with('…'), "{}", told[2]);
}

/// A name of few columns but many bytes (characters that take no room) is noted
/// within a bound in bytes too; and of a note too long to be read whole, what fits
/// is read. Before, such a name was noted whole (tens of kilobytes for one file),
/// and a note past the bytes read was told as nothing at all.
#[tokio::test]
async fn a_note_too_long_is_read_as_far_as_it_fits_and_names_are_bounded_in_bytes() {
    let wide = format!("a{}.mp4", "\u{200b}".repeat(10_000));
    let name = noted_name(&wide);
    assert!(name.len() <= MAX_NOTED_NAME_BYTES, "{}", name.len());
    assert!(name.starts_with('a') && name.ends_with('…'));

    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    // Forty notes of 3000 bytes each, as something else could have written them.
    let all: Vec<Noted> = (0..40)
        .map(|upload| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name: format!("{upload}-{}", "x".repeat(3000)),
            size: 1,
            waiting: false,
            handed: false,
        })
        .collect();
    let bytes = encode(&all, 0);
    assert!(bytes.len() > MAX_NOTE_BYTES);
    client
        .state_store()
        .set_custom_value(UNDER_WAY, bytes)
        .await
        .unwrap();
    let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
    assert!((20..=21).contains(&told.len()), "{}", told.len());
    // Those past what was read are counted.
    assert_eq!(told.len() + more, 40);
    assert!(told[0].name.starts_with("0-x"), "{}", told[0].name);
    assert!(
        told.iter()
            .all(|cut| crate::text::width(&cut.name) == MAX_NOTED_NAME)
    );
}

/// A file waiting its turn behind an upload is noted as under way, so that a page
/// closed before it goes has it told at the next start, by its clean name; one that
/// went on, or was put away, is forgotten. Before, only the upload that ran was
/// noted: those waiting behind it were lost without a word.
#[tokio::test]
async fn a_file_waiting_its_turn_is_told_at_the_next_start() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let uploads = BigUploads::new(client.clone(), events);
    let waiting = |upload: u64, name: &str, size: u64| WaitingFile {
        upload,
        name: name.to_owned(),
        size,
    };
    uploads
        .note_waiting(
            "!room:localhost",
            vec![
                waiting(2, "../next\u{7}.mp4", 9),
                waiting((1 << 62) + 1, "photo.png", 3),
            ],
        )
        .await;
    uploads
        .note_waiting("!room:localhost", vec![waiting(3, "gone.mp4", 4)])
        .await;
    uploads.forget_waiting(&[3]).await;
    assert_eq!(
        uploads.noted(),
        [
            (2, "next.mp4".to_owned()),
            ((1 << 62) + 1, "photo.png".to_owned())
        ]
    );
    let told: Vec<(String, u64, bool)> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| (cut.name, cut.size, cut.waiting))
        .collect();
    assert_eq!(
        told,
        [
            ("next.mp4".to_owned(), 9, true),
            ("photo.png".to_owned(), 3, true)
        ]
    );

    // A note that does not say whether it waited was of an upload that started.
    uploads.told().await;
    client
        .state_store()
        .set_custom_value(
            UNDER_WAY,
            br#"{"upload":1,"room_id":"!room:localhost","name":"film.mp4","size":5}"#.to_vec(),
        )
        .await
        .unwrap();
    let (told, _) = take_interrupted(&client, &AtomicBool::default()).await;
    assert_eq!(
        (told[0].name.as_str(), told[0].waiting),
        ("film.mp4", false)
    );
}

/// Past the most notes kept, the oldest file waiting its turn makes room, never an
/// upload that started: that one is the most worth naming after a closed page. With
/// only started ones noted, a new note is not taken. Each one left out is counted,
/// and the next start has the count (one that ends meanwhile is counted no more).
/// Before, the oldest note of all went, which was the upload under way, and the
/// next start told fewer files than were lost, as if that were all.
#[tokio::test]
async fn waiting_notes_make_room_first_and_those_left_out_are_counted() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let note = |upload: u64, waiting: bool| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name: format!("{upload}.mp4"),
        size: 1,
        waiting,
        handed: false,
    };
    let under_way = UnderWay::new(client.clone());
    let numbers = |under_way: &UnderWay| -> Vec<u64> {
        under_way
            .noted
            .try_lock()
            .map(|notes| notes.all.iter().map(|noted| noted.upload).collect())
            .unwrap_or_default()
    };
    // The upload under way first, two files waiting, then more uploads up to the most.
    under_way.note(note(1, false)).await;
    under_way.note_all(vec![note(2, true), note(3, true)]).await;
    for upload in 4..=MAX_NOTED as u64 {
        under_way.note(note(upload, false)).await;
    }
    assert_eq!(numbers(&under_way).len(), MAX_NOTED);
    under_way.note(note(100, false)).await;
    under_way.note(note(101, true)).await;
    let noted = numbers(&under_way);
    assert_eq!(noted.len(), MAX_NOTED);
    assert_eq!(noted[0], 1, "the upload under way stays");
    assert!(!noted.contains(&2) && !noted.contains(&3), "{noted:?}");
    assert!(noted.contains(&100) && noted.contains(&101), "{noted:?}");

    // Only started ones: nothing makes room, the new one is not noted.
    under_way.forget(101).await;
    under_way.note(note(102, false)).await;
    under_way.note(note(103, true)).await;
    under_way.note(note(104, false)).await;
    let noted = numbers(&under_way);
    assert_eq!(noted.len(), MAX_NOTED);
    assert_eq!(noted[0], 1);
    assert!(noted.contains(&102), "{noted:?}");
    assert!(!noted.contains(&103) && !noted.contains(&104), "{noted:?}");

    // Left out: 2, 3, 103 and 104. One of them is put away, and is counted no more.
    under_way.forget(3).await;
    let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
    assert_eq!(told.len(), MAX_NOTED);
    assert_eq!(told[0].name, "1.mp4");
    assert_eq!(more, 3);
}

/// While the worker's write fence is up (a frozen page, or one another took the
/// session from), the note of uploads under way is not written, nor taken from the
/// store at a start; once it is down, the next write has them all. Before, the note
/// was written whatever the fence said, over that of the page that had the session.
#[tokio::test]
async fn the_note_of_uploads_is_not_written_while_the_write_fence_is_up() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(true));
    uploads.set_write_fence(Arc::clone(&fence));
    let waiting = |upload: u64, name: &str| WaitingFile {
        upload,
        name: name.to_owned(),
        size: 1,
    };
    uploads
        .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
        .await;
    let store = client.state_store();
    assert_eq!(store.get_custom_value(UNDER_WAY).await.unwrap(), None);

    fence.store(false, Ordering::SeqCst);
    uploads
        .note_waiting("!room:localhost", vec![waiting(2, "two.png")])
        .await;
    // Taken at a start while the fence is up: nothing, and the note stays.
    assert!(
        take_interrupted(&client, &AtomicBool::new(true))
            .await
            .0
            .is_empty()
    );
    let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(names, ["one.png", "two.png"]);
}

/// Uploads a page cut off are kept until the app has told of them: a page closed
/// before that has them told at the next start, with those cut off since; once
/// told, they are not told again. Before, they were removed from the store as the
/// session started, and a page closed before its rooms were listed (when they are
/// told) lost them without a word.
#[tokio::test]
async fn uploads_cut_off_are_kept_until_they_are_told() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let uploads = BigUploads::new(client.clone(), events);
    let note = |upload: u64, name: &str| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name: name.to_owned(),
        size: 1,
        waiting: false,
        handed: false,
    };
    let store = client.state_store();
    let names = || async {
        take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect::<Vec<String>>()
    };
    store
        .set_custom_value(UNDER_WAY, encode(&[note(1, "one.mp4")], 0))
        .await
        .unwrap();
    assert_eq!(names().await, ["one.mp4"]);
    // The page closed before they were told: told at the next start.
    assert_eq!(names().await, ["one.mp4"]);
    // Another cut off since (numbers start again with each page).
    store
        .set_custom_value(UNDER_WAY, encode(&[note(1, "two.mp4")], 0))
        .await
        .unwrap();
    assert_eq!(names().await, ["one.mp4", "two.mp4"]);
    uploads.told().await;
    assert!(names().await.is_empty());
}

/// A start may end after it has put those that were under way among the untold ones, and before it
/// has taken their own note away. The next one, and the count for a session that has ended for good,
/// find both notes then, and count each upload once: also those that a note only counts, and those
/// that there was no room to name.
#[tokio::test]
async fn a_start_that_ended_half_way_has_no_upload_counted_twice() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let store = client.state_store();
    let noted = |names: std::ops::Range<usize>, more: usize| {
        let named = names.map(|n| Noted {
            upload: n as u64,
            room_id: "!room:localhost".into(),
            name: format!("{n}.mp4"),
            size: 1,
            waiting: n > 0,
            handed: false,
        });
        encode(&named.collect::<Vec<_>>(), more)
    };
    // Untold, then under way: how many are named, and how many more there were.
    for ((found, more), (cut, cut_more)) in [
        ((0, 0), (3, 4)),
        ((2, 1), (3, 4)),
        ((2, 5), (1, 0)),
        ((MAX_NOTED - 2, 0), (5, 0)),
        ((MAX_NOTED - 2, 6), (5, 2)),
        ((MAX_NOTED, 0), (4, 1)),
        ((MAX_NOTED, 3), (5, 2)),
        ((MAX_NOTED, 0), (MAX_NOTED, 0)),
    ] {
        let what = format!("({found}, {more}), ({cut}, {cut_more})");
        let all = found + more + cut + cut_more;
        let under_way = noted(found..found + cut, cut_more);
        let untold = noted(0..found, more);
        store.set_custom_value(UNTOLD, untold).await.unwrap();
        for start in ["the first", "after one that ended half way", "again"] {
            let cut = under_way.clone();
            store.set_custom_value(UNDER_WAY, cut).await.unwrap();
            assert_eq!(left_in(store).await.unwrap(), all, "{what}: {start}");
            let (named, more) = take_interrupted(&client, &AtomicBool::default()).await;
            assert_eq!(named.len() + more, all, "{what}: {start}");
            assert_eq!(left_in(store).await.unwrap(), all, "{what}: {start}");
        }
    }
}

/// After a pause the app says which uploads are still under way: only those stay
/// noted (a forget the paused worker dropped leaves no note behind), and the note is
/// written even where that changes nothing (a write the fence held back is made up).
/// A file noted again keeps its place.
#[tokio::test]
async fn after_a_pause_only_the_uploads_the_app_still_has_stay_noted() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(false));
    uploads.set_write_fence(Arc::clone(&fence));
    let waiting = |upload: u64, name: &str| WaitingFile {
        upload,
        name: name.to_owned(),
        size: 1,
    };
    uploads
        .note_waiting(
            "!room:localhost",
            vec![waiting(1, "one.png"), waiting(2, "two.png")],
        )
        .await;
    // Frozen: the forget of 2 never comes, nor is 3's note written.
    fence.store(true, Ordering::SeqCst);
    uploads
        .note_waiting("!room:localhost", vec![waiting(3, "three.png")])
        .await;
    fence.store(false, Ordering::SeqCst);
    let in_store = || async {
        read_note(&client, UNDER_WAY)
            .await
            .0
            .into_iter()
            .map(|noted| noted.name)
            .collect::<Vec<String>>()
    };
    assert_eq!(in_store().await, ["one.png", "two.png"]);
    // All of them are still under way: nothing changes, and the note is written all
    // the same, 3's with it.
    uploads.keep(&[1, 2, 3]).await;
    assert_eq!(in_store().await, ["one.png", "two.png", "three.png"]);
    // Told again on resume: 1 keeps its place.
    uploads
        .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
        .await;
    uploads.keep(&[1, 3]).await;
    assert_eq!(
        uploads.noted(),
        [(1, "one.png".to_owned()), (3, "three.png".to_owned())]
    );
    let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(names, ["one.png", "three.png"]);
}
