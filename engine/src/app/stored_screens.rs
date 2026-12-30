//! Every kind of window has a stored screen (`docs/developers/TESTING.md`), so that nobody changes
//! its look without having seen it. Most are stored by the tests of their subject; the few windows
//! that have none there are drawn here, as the inventory opens them.

use std::path::{Path, PathBuf};

use super::App;
use super::inventory::fixtures;
use super::needs::Seat;
use crate::action::Action;
use crate::crash;
use crate::modal::tests::{KINDS, SCREENS};
use crate::platform::Platform;
use crate::ui::rows_in_view::none;

/// The names of all stored screens, without the ending of the file.
fn stored() -> Vec<String> {
    let mut found = Vec::new();
    let mut open: Vec<PathBuf> = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(folder) = open.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                open.push(path);
            } else if let Some(name) = name.strip_suffix(".snap") {
                found.push(name.to_owned());
            }
        }
    }
    found
}

#[test]
fn every_kind_of_window_has_a_stored_screen() {
    let stored = stored();
    let mut wrong = Vec::new();
    for (kind, screen) in KINDS.iter().zip(SCREENS) {
        let ending = format!("__{screen}");
        if !stored.iter().any(|name| name.ends_with(&ending)) {
            wrong.push(format!(
                "there is no stored screen `{screen}` for `Modal::{kind}`, which `kinds!` in \
                 engine/src/modal/tests.rs names. Store one of the window at 80 columns and 24 \
                 lines, as docs/developers/TESTING.md says under \"Stored screens\""
            ));
        }
    }
    none(&wrong);
}

/// The window of that name in the inventory.
fn drawn(window: &str) -> String {
    let mut all = fixtures().into_iter();
    let window = all.find(|fixture| fixture.name == window).unwrap();
    opened(window.setup)
}

fn opened(open: impl FnOnce(&mut App)) -> String {
    let mut seat = Seat::of_size(80, 24);
    // (Some open beside something on the screen.)
    seat.seen();
    open(&mut seat.app);
    assert!(seat.app.modal.is_some(), "the window did not open");
    seat.seen();
    seat.text()
}

#[test]
fn the_window_of_quick_reactions_looks_as_stored() {
    insta::assert_snapshot!("window_quick_reactions", drawn("quick reactions"));
}

#[test]
fn the_window_for_a_new_poll_looks_as_stored() {
    insta::assert_snapshot!("window_poll_form", drawn("poll form"));
}

#[test]
fn the_window_for_a_vote_looks_as_stored() {
    insta::assert_snapshot!("window_poll_vote", drawn("poll vote"));
}

#[test]
fn the_window_of_stickers_looks_as_stored() {
    insta::assert_snapshot!("window_stickers", drawn("stickers"));
}

#[test]
fn the_window_after_a_crash_looks_as_stored() {
    let note = crash::format_note(
        Platform::Terminal,
        crash::CrashPart::Ui,
        Some("717c556 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/ui/timeline.rs"),
        Some(412),
        Some(1_797_430_925),
    );
    let open = |app: &mut App| {
        // (The stored screen is to outlive the next release.)
        app.set_crash_note(Some(note.replace(env!("CARGO_PKG_VERSION"), "1.2.3")));
        app.perform(Action::ShowCrashNote);
    };
    insta::assert_snapshot!("window_crash_note", opened(open));
}
