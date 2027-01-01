//! What a worker that begins its session anew answers to what it is asked, and who hears that. The
//! app drops what looks like an answer to a window that asks again by itself
//! ([`App::is_refusal`]). For everything else somebody has to hear that nothing comes of it.

use std::collections::BTreeSet;

use super::super::App;
use super::super::needs::Seat;
use super::super::samples::{self, whole_kind_of};
use crate::matrix::{
    MatrixEvent, every_command, matrix_event_channel, refuse_command_during_restart,
};
use crate::ui::rows_in_view::none;

/// The refusals that the app hears, and who tells the user: nobody asks again for what the user
/// wanted. The names are those of `whole_kind_of` in `samples.rs`.
const HEARD: &[(&str, &str)] = &[
    ("ActionFailed", "a toast, whatever was to be done"),
    ("Agent(Fetched)", "whoever asked `matrix-rat serve`"),
    ("Agent(Found)", "whoever asked `matrix-rat serve`"),
    ("Agent(Reacted)", "whoever asked `matrix-rat serve`"),
    ("Agent(Read)", "whoever asked `matrix-rat serve`"),
    ("Agent(Sent)", "whoever asked `matrix-rat serve`"),
    (
        "Agent(WatchEnded)",
        "`matrix-rat serve`, which watches again",
    ),
    ("AudioFetched", "a toast, instead of the sound"),
    (
        "BigUpload",
        "the message of the file, which offers to try again",
    ),
    ("CallDeclineResult", "a toast"),
    ("CallLink", "a toast"),
    ("Collect(Archived)", "the window of the archive, or a toast"),
    (
        "Collect(GalleryDone)",
        "the gallery, which goes on at its last row",
    ),
    ("Collect(Unread)", "the window of the summary"),
    ("DateEvent", "a toast, instead of the jump"),
    ("DecryptionRetried", "a toast"),
    ("EditNotSent", "the message box: the change is back in it"),
    ("FileSaved", "a toast, if the file is still waited for"),
    ("FilesNotSent", "the message box: the files are back in it"),
    ("ForwardResult", "a toast"),
    ("IgnoreResult", "a toast, and the window of the person"),
    (
        "ImagePackGlobalResult",
        "a toast: the switch stays as it was",
    ),
    ("JumpFailed", "a toast, instead of the jump"),
    (
        "NotDeleted",
        "the changes of the message: they are there again",
    ),
    (
        "OwnProfileResult",
        "the window of the own profile, or a toast",
    ),
    ("PaginateFailed", "the chat, which asks again after a while"),
    ("RecoverResult", "the window of the recovery key"),
    (
        "ReportResult",
        "a window of its own, or a toast and then that",
    ),
    ("SpeechFetched", "the text below the voice message"),
    ("TextNotSent", "the message box: the text is back in it"),
    ("VideoFetched", "the player, which offers to open it again"),
];

/// What the worker answers as it refuses every command there is.
fn refusals() -> Vec<MatrixEvent> {
    let (events, mut refusals) = matrix_event_channel();
    for command in every_command() {
        refuse_command_during_restart(command, &events);
    }
    std::iter::from_fn(|| refusals.try_recv().ok()).collect()
}

fn dropped<'a>(app: &App, events: impl IntoIterator<Item = &'a MatrixEvent>) -> BTreeSet<String> {
    let events = events.into_iter().filter(|event| app.is_refusal(event));
    events.map(whole_kind_of).collect()
}

/// A command whose refusal is not thought of says "nothing found" or an error in a window, and
/// that stands there although the window has asked again.
#[test]
fn every_refusal_is_dropped_or_heard_by_somebody() {
    let mut seat = Seat::new();
    let refusals = refusals();
    let all: BTreeSet<String> = refusals.iter().map(whole_kind_of).collect();
    assert!(all.len() > HEARD.len(), "{all:#?}");
    let while_it_works = dropped(&seat.app, &refusals);
    assert!(while_it_works.is_empty(), "{while_it_works:#?}");

    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    let drops = dropped(&seat.app, &refusals);
    let is_heard = |kind: &str| HEARD.iter().any(|(named, _)| *named == kind);
    let mut wrong = Vec::new();
    for kind in &all {
        match (drops.contains(kind), is_heard(kind)) {
            (true, false) | (false, true) => {}
            (false, false) => wrong.push(format!(
                "`{kind}` is what the worker answers to a command that it refuses while it begins \
                 its session anew. If the window that asked asks again once there is a session (in \
                 `resume_after_restart` in engine/src/app/worker_restart.rs), name it in \
                 `App::is_refusal` in engine/src/app/matrix_events.rs. If nobody asks again, name \
                 it in HEARD in engine/src/app/worker_restart/refusals.rs with who tells the user."
            )),
            (true, true) => wrong.push(format!(
                "`{kind}` is dropped by `App::is_refusal` in engine/src/app/matrix_events.rs, so \
                 nobody hears it: take it out there, or out of HEARD in \
                 engine/src/app/worker_restart/refusals.rs."
            )),
        }
    }
    for (kind, _) in HEARD {
        if !all.contains(*kind) {
            wrong.push(format!(
                "No refusal is `{kind}` any more: take it out of HEARD in \
                 engine/src/app/worker_restart/refusals.rs."
            ));
        }
    }

    let asked = samples::Asked {
        app: &seat.app,
        commands: &[],
    };
    let events = samples::EVENTS.iter().flat_map(|(_, make)| make(&asked));
    let events: Vec<MatrixEvent> = events.collect();
    for kind in dropped(&seat.app, &events).difference(&all) {
        wrong.push(format!(
            "The worker refuses nothing with `{kind}`: take it out of `App::is_refusal` in \
             engine/src/app/matrix_events.rs."
        ));
    }
    none(&wrong);
}
