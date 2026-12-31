//! A file is told of once after the session that it went with: by the store of that session, which
//! names those that go around the send queue or waited behind such a one, or as one of those that
//! the app counts. Both together are as many as the question before a logout counted.

use std::collections::BTreeSet;

use super::*;
use crate::files::{Picked, PickedFile, Source};
use crate::input::KeyCode;
use crate::matrix::{BigUploadCmd, BigUploadState, BigUploadUpdate, Queued};
use crate::platform::Platform;

/// The app in the browser, where files can be large, and what its worker has heard.
struct Stage {
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,
    /// What the store names, by the numbers of the files.
    named: BTreeSet<u64>,
    /// The last send of files that had waited, and what they are named by. The worker forgets that
    /// as it answers.
    waited: Option<(u64, Vec<u64>)>,
    /// What the app has counted.
    counted: Option<Counts>,
}

impl Stage {
    /// Two files and a voice message in one message box, and on their way from another a large file
    /// and the two that were chosen after it.
    fn new() -> Self {
        let (mut app, commands) = logged_in();
        app.set_platform(Platform::Browser);
        for name in ["one.txt", "two.txt"] {
            put(&mut app, name);
        }
        records(&mut app, THERE);
        let film = PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 1000]);
        let film = Picked::Read(Source::Picked(film));
        app.on_files(vec![film, small("three.txt"), small("four.txt")]);
        app.after_a_pause();
        app.on_event(crate::app::tests::key(KeyCode::Enter));
        assert!(app.attachments().is_empty(), "they are sent");
        Self {
            app,
            commands,
            named: BTreeSet::new(),
            waited: None,
            counted: None,
        }
    }

    fn worker_hears(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                MatrixCmd::BigUpload(BigUploadCmd::Waiting { files, .. }) => {
                    self.named.extend(files.iter().map(|file| file.upload));
                }
                MatrixCmd::BigUpload(BigUploadCmd::Start { upload, .. }) => {
                    self.named.insert(upload);
                }
                MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }) => {
                    self.named.retain(|one| !uploads.contains(one));
                }
                MatrixCmd::SendFiles { send, noted, .. } => self.waited = Some((send, noted)),
                MatrixCmd::KeepDrafts { unsent, .. } => {
                    assert!(self.counted.is_none(), "it is told once");
                    self.counted = Some(counts(unsent));
                }
                _ => {}
            }
        }
    }

    /// The large file is refused, as the session is over, and the two behind it go to the worker.
    fn large_one_is_refused(&mut self) {
        self.app.on_matrix(MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 1,
            attempt: 1,
            state: BigUploadState::Failed("the session is over".to_owned()),
        }));
        self.worker_hears();
        assert!(self.waited.is_some(), "those behind it go on");
    }

    /// The session has taken these up, and answers them as it ends.
    fn worker_answers(&mut self) {
        let (send, noted) = self.waited.take().expect("they were sent");
        self.named.retain(|one| !noted.contains(one));
        let reason = "stopped".to_owned();
        self.app
            .on_matrix(MatrixEvent::FilesNotSent { send, reason });
    }

    /// The worker crashes, and another one begins.
    fn worker_crashes(&mut self) {
        self.app.on_matrix(MatrixEvent::WorkerCrashing);
        self.app.on_worker_crashed(true);
        let (handle, commands) = MatrixHandle::for_test();
        self.commands = commands;
        self.app.attach_worker(handle);
    }

    fn question(&mut self) -> String {
        self.app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: Queued::Nothing,
            drafts: Vec::new(),
        });
        let words = self.app.unsent_words();
        words.expect("something is not sent").0
    }
}

fn small(name: &str) -> Picked {
    Picked::Read(Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: b"notes".as_slice().into(),
        video: None,
        small: None,
    })
}

/// A file waits in the message box of the other room.
fn put(app: &mut App, name: &str) {
    let Picked::Read(source) = small(name) else {
        unreachable!();
    };
    let name = name.to_owned();
    let file = crate::upload::Chosen {
        source,
        name,
        size: 5,
    };
    let waiting = app.attach.pending.entry((THERE.to_owned(), None));
    waiting.or_default().push(file);
}

#[test]
fn a_file_that_the_store_names_is_not_counted_by_the_app_as_well() {
    type Before = fn(&mut Stage);
    let on_its_way: Before = |_| {};
    let refused: Before = Stage::large_one_is_refused;
    let answered: Before = |stage| {
        stage.large_one_is_refused();
        stage.worker_answers();
    };
    let crashed: Before = Stage::worker_crashes;
    let crashed_late: Before = |stage| {
        stage.large_one_is_refused();
        stage.worker_crashes();
    };
    // What the store names, and how many files the app counts beside it.
    for (what, before, named, files) in [
        ("on its way", on_its_way, 3, 2),
        ("refused", refused, 3, 2),
        ("refused, and the others answered", answered, 1, 4),
        ("a crash", crashed, 3, 2),
        ("refused, and a crash", crashed_late, 3, 2),
    ] {
        for for_good in [true, false] {
            let mut stage = Stage::new();
            stage.worker_hears();
            let asked = "1 voice message and 5 files are not sent yet";
            assert_eq!(stage.question(), asked, "{what}");
            before(&mut stage);
            assert_eq!(stage.question(), asked, "{what}: in the same words");
            ends(&mut stage.app, for_good);
            stage.worker_hears();
            assert_eq!(stage.named.len(), named, "{what}");
            assert_eq!(stage.counted, Some((files, 1, 0)), "{what}, {for_good}");
            assert_eq!(named + files, 5, "{what}: all of them, each once");
        }
    }
}
