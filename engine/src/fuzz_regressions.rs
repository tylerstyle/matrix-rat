//! What the fuzzers found, replayed on every test run, without a fuzzer: every file in
//! `fuzz/regressions/<target>/` (a case a fuzzer once found, copied there by
//! `fuzz/run.sh`) and in `fuzz/corpus/<target>/` (the seeds) goes through the same check
//! as in the fuzzer (`crate::fuzzing`), and must pass it in time.
//!
//! A case found before its fix is listed in [`OPEN`] with the reason, and replayed by an
//! ignored test of its own; the fix removes both, and from then on the folder's test
//! holds it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fuzzing::{Check, TARGETS};
use crate::time::Instant;

/// Cases in `fuzz/regressions/` that fail until their fix lands: (target, file). Their
/// findings are in the reasons of the ignored tests below.
const OPEN: &[(&str, &str)] = &[
    ("rich_html", "ol-start-u32-max"),
    ("rich_plain", "geo-semicolons-64k"),
    ("text", "arabic-lam-alef"),
    ("text", "hebrew-joiner"),
    ("format", "spoiler-table-rows-48k"),
    ("keys", "alt-u-umlaut"),
    ("keys", "strg-o-umlaut"),
    ("keys", "alt-rat"),
    ("keys", "byte-four-inside-a-char"),
    ("text", "first-line-tab"),
    ("edit_marks", "matrix-to-percent-e-acute"),
    ("osc11", "hash-a-e-acute"),
    ("addresses", "e-acute"),
];

/// Longer than this for one case is work growing faster than its input, not a slow
/// machine: the unoptimised test build takes well under a second for every seed.
const BUDGET: Duration = Duration::from_secs(10);

fn fuzz_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz")
}

/// The files of `fuzz/<kind>/<target>/`, by name (a `.gitkeep` and the like left out).
fn cases(kind: &str, target: &str) -> Vec<PathBuf> {
    let dir = fuzz_dir().join(kind).join(target);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
        })
        .collect();
    files.sort();
    files
}

fn check(target: &str) -> Check {
    TARGETS
        .iter()
        .find(|(name, _)| *name == target)
        .map(|(_, check)| *check)
        .unwrap_or_else(|| panic!("no fuzz target {target}"))
}

/// Runs one case through its check; what went wrong, if anything.
fn replay(target: &str, path: &Path) -> Option<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => return Some(format!("{}: unreadable: {err}", path.display())),
    };
    let check = check(target);
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(|| check(&bytes));
    let took = started.elapsed();
    match outcome {
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("a panic");
            Some(format!("{}: {why}", path.display()))
        }
        Ok(()) if took > BUDGET => Some(format!("{}: took {took:?}", path.display())),
        Ok(()) => None,
    }
}

fn is_open(target: &str, path: &Path) -> bool {
    OPEN.iter().any(|(open_target, file)| {
        *open_target == target && path.file_name().and_then(|name| name.to_str()) == Some(file)
    })
}

/// Every file of `fuzz/<kind>/` that is not open, through its target's check.
fn replay_all(kind: &str) -> (usize, Vec<String>) {
    let mut ran = 0;
    let mut failed = Vec::new();
    for (target, _) in TARGETS {
        for path in cases(kind, target) {
            if is_open(target, &path) {
                continue;
            }
            ran += 1;
            failed.extend(replay(target, &path));
        }
    }
    (ran, failed)
}

fn replay_open(target: &str, file: &str) {
    assert!(
        is_open(target, Path::new(file)),
        "{target}/{file} is not in OPEN"
    );
    let path = fuzz_dir().join("regressions").join(target).join(file);
    if let Some(failure) = replay(target, &path) {
        panic!("{failure}");
    }
}

#[test]
fn every_seed_passes_its_fuzz_target() {
    let (ran, failed) = replay_all("corpus");
    assert!(
        ran >= TARGETS.len(),
        "only {ran} seeds found in fuzz/corpus"
    );
    assert!(failed.is_empty(), "seeds that fail:\n{}", failed.join("\n"));
}

#[test]
fn every_case_the_fuzzers_found_stays_fixed() {
    let (_, failed) = replay_all("regressions");
    assert!(
        failed.is_empty(),
        "found cases that fail again:\n{}",
        failed.join("\n")
    );
}

/// The folders, the fuzz targets and [`TARGETS`] name the same targets, every target has
/// seeds, and every open case is there: a target added on one side only would never run.
#[test]
fn the_fuzz_folders_and_the_targets_agree() {
    let names = |dir: &Path, files: bool| -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            panic!("{} is missing", dir.display());
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| if files { path.is_file() } else { path.is_dir() })
            .filter_map(|path| {
                let name = if files {
                    path.file_stem()
                } else {
                    path.file_name()
                };
                name.and_then(|name| name.to_str()).map(str::to_owned)
            })
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names
    };
    let mut targets: Vec<String> = TARGETS.iter().map(|(name, _)| (*name).to_owned()).collect();
    targets.sort();
    let fuzz = fuzz_dir();
    assert_eq!(
        names(&fuzz.join("fuzz_targets"), true),
        targets,
        "fuzz/fuzz_targets/"
    );
    assert_eq!(names(&fuzz.join("corpus"), false), targets, "fuzz/corpus/");
    for name in names(&fuzz.join("regressions"), false) {
        assert!(
            targets.contains(&name),
            "fuzz/regressions/{name} has no target"
        );
    }
    for target in &targets {
        assert!(!cases("corpus", target).is_empty(), "no seeds for {target}");
    }
    let manifest = std::fs::read_to_string(fuzz.join("Cargo.toml")).unwrap_or_default();
    for target in &targets {
        assert!(
            manifest.contains(&format!("name = \"{target}\"")),
            "fuzz/Cargo.toml has no [[bin]] {target}"
        );
    }
    for (target, file) in OPEN {
        assert!(
            fuzz.join("regressions").join(target).join(file).is_file(),
            "the open case {target}/{file} is missing"
        );
    }
}

#[test]
#[ignore = "C2-2: `<ol start>` overflows u32 (rich.rs); fixed on branch hostile-input"]
fn an_ordered_list_that_starts_at_the_largest_number_counts_on() {
    replay_open("rich_html", "ol-start-u32-max");
}

#[test]
#[ignore = "C2-1: `geo:` candidates are scanned to the end each (rich.rs); fixed on branch hostile-input"]
fn a_body_of_64k_geo_candidates_is_read_in_time() {
    replay_open("rich_plain", "geo-semicolons-64k");
}

#[test]
#[ignore = "C2-3: our width is not what ratatui draws (text.rs); fixed on branch hostile-input"]
fn arabic_lam_alef_takes_the_cells_ratatui_draws() {
    replay_open("text", "arabic-lam-alef");
}

#[test]
#[ignore = "C2-3: our width is not what ratatui draws (text.rs); fixed on branch hostile-input"]
fn hebrew_with_a_joiner_takes_the_cells_ratatui_draws() {
    replay_open("text", "hebrew-joiner");
}

#[test]
#[ignore = "C2-5: tighten_spoilers walks the block per delimiter row (format.rs); fixed on branch hostile-input"]
fn a_long_table_with_a_spoiler_is_formatted_in_time() {
    replay_open("format", "spoiler-table-rows-48k");
}

#[test]
#[ignore = "S-2: parse_key slices `alt-ü` inside the ü (keymap.rs); fixed on branch hostile-input"]
fn alt_u_umlaut_in_the_key_config_is_read() {
    replay_open("keys", "alt-u-umlaut");
}

#[test]
#[ignore = "S-2: parse_key slices `strg-ö` inside the ö (keymap.rs); fixed on branch hostile-input"]
fn strg_o_umlaut_in_the_key_config_is_refused() {
    replay_open("keys", "strg-o-umlaut");
}

#[test]
#[ignore = "S-2: parse_key slices `alt-🐀` inside the 🐀 (keymap.rs); fixed on branch hostile-input"]
fn alt_with_an_emoji_in_the_key_config_is_read() {
    replay_open("keys", "alt-rat");
}

#[test]
#[ignore = "S-2, found by the fuzzer: parse_key's `alt-` check slices `ƹFƹ` inside the second ƹ (keymap.rs:1109); fixed on branch hostile-input"]
fn a_key_with_a_wide_character_at_its_fifth_byte_is_read() {
    replay_open("keys", "byte-four-inside-a-char");
}

#[test]
#[ignore = "found by the fuzz seeds: first_line cuts to its width before tabs become four spaces (text.rs); not fixed yet"]
fn the_first_line_of_a_body_with_a_tab_fits_its_width() {
    replay_open("text", "first-line-tab");
}

#[test]
#[ignore = "S-3: percent_decode slices `%aé` inside the é (complete.rs); fixed on branch hostile-input"]
fn a_matrix_to_link_with_a_percent_before_e_acute_starts_an_edit() {
    replay_open("edit_marks", "matrix-to-percent-e-acute");
}

#[test]
#[ignore = "S-4: the OSC 11 colour `#aéaaa` is sliced inside the é (termquery.rs); fixed on branch hostile-input"]
fn a_background_colour_with_e_acute_is_refused() {
    replay_open("osc11", "hash-a-e-acute");
}

#[test]
#[ignore = "manage.rs:92: checked_room slices `é` inside the é; fixed on branch hostile-input"]
fn a_room_id_that_starts_with_e_acute_is_refused() {
    replay_open("addresses", "e-acute");
}
