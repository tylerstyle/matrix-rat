//! After a session has ended the app is as good as a new one.
//!
//! An app is filled with what a session can leave: every window (`app::inventory`), every action of
//! the key bindings, every event a worker sends (`app::samples`), what a user can have under way
//! (`BEGUN`), and the runs of `app::random`. Then the session ends, by the user's logout or by the
//! server, and the app is compared, field by field, with one that has just been started; and once
//! more after somebody else has logged in to both.
//!
//! What sees the fields is [`fields!`], a pattern without `..`: a new field of `App`, or of a state
//! listed with it, does not compile here until it is named. A field is compared by its own fields
//! where its type has such a line, else by `==`, else by its `Debug` text or the number of what it
//! holds. A difference is told by its path and its type, never by what is in it.
//!
//! | File | What you find or write there |
//! |---|---|
//! | `fields.rs` | the fields of `App` and of the states in it: a new field is named here |
//! | `stays.rs` | [`STAYS`]: what may differ from a new app, and why |
//! | `not_seen.rs` | what this cannot see: the fields that nothing here fills ([`NEVER_FILLED`]), and those whose text may leave something out ([`BY_DEBUG`]) |
//! | `begun.rs` | what a user can have under way, each made in an app |
//! | `stage.rs` | an app with the worker, the storage and the shell around it, and the end of its session |
//! | `runs.rs` | fills the apps, ends their sessions and gathers what was found |
//! | `look.rs` | how two apps are compared |
//!
//! The three lists are held to what is found. In this file are the tests.

mod begun;
mod fields;
mod look;
mod not_seen;
mod runs;
mod stage;
mod stays;

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::samples;
pub(crate) use look::{
    ByCount, ByDebug, ByEq, ByFields, Fields, Holds, Look, NotAtAll, Pair, fields,
};
use not_seen::{BY_DEBUG, NEVER_FILLED};
use runs::{BROWSER_PART, RANDOM_PART, Report, TERMINAL_PART};
use stays::STAYS;

/// The fields that differ and may not, with where and after what.
fn not_allowed(part: usize) -> String {
    let mut lines = String::new();
    for (path, (of, places)) in &Report::of(part).left {
        for ((end, later), names) in places {
            if STAYS.iter().any(|stays| stays.allows(path, *end, *later)) {
                continue;
            }
            let when = if *later { ", then a login" } else { "" };
            let some = names.iter().take(3).cloned().collect::<Vec<_>>();
            let _ = writeln!(
                lines,
                "{path} ({of}): {end:?}{when}: {} times, after {}",
                names.len(),
                some.join("; ")
            );
        }
    }
    lines
}

/// That what `part` left is allowed: its fields and fillings are told, nothing in them.
fn assert_as_good_as_new(part: usize) {
    let Report {
        ended, not_ended, ..
    } = Report::of(part);
    // At most one in twenty.
    assert!(
        *ended > 0 && not_ended.len() * 20 <= *ended + not_ended.len(),
        "{ended} sessions could be ended, {} not: after {}",
        not_ended.len(),
        not_ended.join("; ")
    );
    let not_allowed = not_allowed(part);
    assert!(
        not_allowed.is_empty(),
        "left of the session; each goes in `App::reset_session`, or stays for a reason that \
         `STAYS` gives:\n{not_allowed}"
    );
}

#[test]
fn a_terminal_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(TERMINAL_PART);
}

#[test]
fn a_browser_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(BROWSER_PART);
}

#[test]
fn whatever_was_done_an_app_whose_session_has_ended_is_as_good_as_new() {
    assert_as_good_as_new(RANDOM_PART);
}

#[test]
fn the_pictures_of_the_samples_are_whole() {
    for (picture, format) in [
        (samples::PNG, image::ImageFormat::Png),
        (samples::GIF, image::ImageFormat::Gif),
    ] {
        let picture = image::load_from_memory_with_format(picture, format).unwrap();
        assert_eq!((picture.width(), picture.height()), (1, 1));
    }
}

/// Red for a field that is new in one of the lists of what is not seen, and for one that is
/// in a list and need not be. The random runs do not count here: what they reach changes with
/// every new key and window.
#[test]
fn the_lists_of_what_stays_and_of_what_is_not_seen_are_true() {
    let mut wrong = String::new();
    for stays in STAYS {
        for path in stays.fields {
            if !stays.is_true_of(path) {
                let _ = writeln!(
                    wrong,
                    "{path} does not differ as `STAYS` says ({:?}: {})",
                    stays.when, stays.why
                );
            }
        }
    }
    let (mut filled, mut by_debug, mut all) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for part in [TERMINAL_PART, BROWSER_PART] {
        let report = Report::of(part);
        filled.extend(report.filled.iter().chain(report.left.keys()));
        by_debug.extend(&report.by_debug);
        all.extend(&report.all);
    }
    let never: BTreeSet<_> = all
        .into_iter()
        .filter(|path| {
            // The rooms of an app are looked at one by one only where the new one has some.
            let whole = path.split_once(".each.").map(|(whole, _)| whole.to_owned());
            !filled.contains(*path) && whole.is_none_or(|whole| !filled.contains(&whole))
        })
        .collect();
    for (list, found, listed) in [
        ("NEVER_FILLED", never, NEVER_FILLED),
        ("BY_DEBUG", by_debug, BY_DEBUG),
    ] {
        let listed: BTreeSet<_> = listed.iter().flat_map(|(_, fields)| *fields).collect();
        for path in &found {
            if !listed.contains(&path.as_str()) {
                let _ = writeln!(wrong, "{path} is not in `{list}`");
            }
        }
        for path in listed {
            if !found.iter().any(|found| found == path) {
                let _ = writeln!(wrong, "{path} need not be in `{list}` any more");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
