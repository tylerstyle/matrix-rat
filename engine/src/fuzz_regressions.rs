//! What the fuzzers found, replayed on every test run, without a fuzzer: every file in
//! `fuzz/regressions/<target>/` (a case a fuzzer once found, copied there by
//! `fuzz/run.sh`) and in `fuzz/corpus/<target>/` (the seeds) goes through the same check
//! as in the fuzzer (`crate::fuzzing`), and must pass it in time.
//!
//! A case found before its fix is listed in [`OPEN`], and replayed by an ignored test of
//! its own that names the finding; the fix takes it out of the list and un-ignores the
//! test, and from then on both that test and the folder's hold it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fuzzing::{Check, TARGETS};
use crate::time::Instant;

/// Cases in `fuzz/regressions/` that fail until their fix lands: (target, file). Their
/// findings are in the reasons of their ignored tests below.
const OPEN: &[(&str, &str)] = &[];

/// Longer than this for one case is work growing faster than its input, not a slow
/// machine: the unoptimised test build takes well under a second for every seed.
const BUDGET: Duration = Duration::from_secs(10);

fn fuzz_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz")
}

/// The files of `fuzz/<kind>/<target>/`, by name (a `.gitkeep` and the like left out).
pub(crate) fn cases(kind: &str, target: &str) -> Vec<PathBuf> {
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

/// One case of `fuzz/regressions/`, which must pass.
fn replay_case(target: &str, file: &str) {
    let path = fuzz_dir().join("regressions").join(target).join(file);
    assert!(path.is_file(), "{target}/{file} is missing");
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

/// The chat's scroll position stands at its maximum until a frame draws the chat, which it
/// does not under the room list of a narrow window: PageUp added to it
/// (app/perform.rs).
#[test]
fn a_page_up_after_the_jump_to_the_oldest_under_the_room_list_stays_there() {
    replay_case("app_events", "page-up-from-the-oldest-under-the-room-list");
}

/// The settings did not follow their selected row into a narrower window: out of sight below
/// it, "Log out" asked with words that stood over all the rows there were (ui/settings.rs).
#[test]
fn log_out_asks_on_its_row_also_when_the_window_gets_low() {
    replay_case("app_events", "log-out-asks-and-the-window-gets-low");
}

/// A fuzzer that starts from files the decoder refuses would hardly find its way to a
/// frame: its seeds are pictures that play, one for each format at least, and one that is
/// made smaller to fit. (`fuzz/animation_seeds.py` writes them.)
#[test]
fn the_seeds_of_the_moving_pictures_play() {
    let mut formats = Vec::new();
    let mut smaller = 0;
    for path in cases("corpus", "animation") {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let (made, (width, height)) = crate::fuzzing::frames_of(&bytes).unwrap();
        let (format, about) = name.split_once('-').unwrap();
        if about == "endless" {
            assert_eq!(made.err(), Some(crate::images::Refused::TooMuch), "{name}");
            continue;
        }
        let animation = made.unwrap_or_else(|why| panic!("{name}: {why:?}"));
        formats.push(format.to_owned());
        let full = (width * height * 4) as usize * animation.frame_count();
        assert_eq!(animation.bytes() < full, about == "smaller", "{name}");
        smaller += usize::from(animation.bytes() < full);
    }
    formats.dedup();
    assert_eq!(formats, ["apng", "gif", "webp"]);
    assert!(smaller >= 2, "{smaller}");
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

/// C2-2: an ordered list's numbers overflowed u32 (`rich/builder.rs`).
#[test]
fn an_ordered_list_that_starts_at_the_largest_number_counts_on() {
    replay_case("rich_html", "ol-start-u32-max");
}

/// C2-1: each `geo:` candidate was scanned to the end of the body (`rich/plain.rs`).
#[test]
fn a_body_of_64k_geo_candidates_is_read_in_time() {
    replay_case("rich_plain", "geo-semicolons-64k");
}

/// Found by the fuzzer: the check counted a letter without a width beside one of four
/// cells, which cannot be split, as a second one (fuzzing.rs).
#[test]
fn a_wide_syllable_beside_a_letter_without_a_width_is_one_row() {
    replay_case("rich_plain", "hangul-four-cells-beside-none");
}

/// Found by the fuzzer: syntect never came back from one short line (vendored and
/// patched since, engine/vendor/syntect).
#[test]
fn a_scala_line_that_sent_the_grammar_in_circles_is_coloured_in_time() {
    replay_case("highlight", "scala-grammar-in-circles");
}

/// Found by the fuzzer: zune-jpeg before 0.5.17 multiplied a broken picture's value past
/// i32 (bitstream.rs), where a build with overflow checks ends; a released one wraps round.
#[test]
fn a_jpeg_whose_values_overflow_is_decoded() {
    replay_case("images", "jpeg-dc-times-quantiser-overflows");
}

/// Found by the fuzzer: jpeg-decoder made up every block of a picture of 85 megapixels in
/// 811 bytes, for seconds (images.rs).
#[test]
fn a_large_jpeg_with_hardly_any_data_is_decided_in_time() {
    replay_case("images", "jpeg-85-megapixels-in-811-bytes");
}

/// C2-3: our width was not the one ratatui draws in (text.rs).
#[test]
fn arabic_lam_alef_takes_the_cells_ratatui_draws() {
    replay_case("text", "arabic-lam-alef");
}

/// C2-3: our width was not the one ratatui draws in (text.rs).
#[test]
fn hebrew_with_a_joiner_takes_the_cells_ratatui_draws() {
    replay_case("text", "hebrew-joiner");
}

/// C2-5: spoilers next to table rows were tightened once per delimiter row (format.rs).
#[test]
fn a_long_table_with_a_spoiler_is_formatted_in_time() {
    replay_case("format", "spoiler-table-rows-48k");
}

/// S-2: parse_key sliced `alt-ü` inside the ü (keymap.rs).
#[test]
fn alt_u_umlaut_in_the_key_config_is_read() {
    replay_case("keys", "alt-u-umlaut");
}

/// S-2: parse_key sliced `strg-ö` inside the ö (keymap.rs).
#[test]
fn strg_o_umlaut_in_the_key_config_is_refused() {
    replay_case("keys", "strg-o-umlaut");
}

/// S-2: parse_key sliced `alt-🐀` inside the 🐀 (keymap.rs).
#[test]
fn alt_with_an_emoji_in_the_key_config_is_read() {
    replay_case("keys", "alt-rat");
}

/// S-2, found by the fuzzer: parse_key's `alt-` check sliced `ƹFƹ` inside the second ƹ (keymap.rs).
#[test]
fn a_key_with_a_wide_character_at_its_fifth_byte_is_read() {
    replay_case("keys", "byte-four-inside-a-char");
}

/// Found by the fuzz seeds: first_line cut to its width before tabs became four spaces (text.rs).
#[test]
fn the_first_line_of_a_body_with_a_tab_fits_its_width() {
    replay_case("text", "first-line-tab");
}

/// S-3: percent_decode sliced `%aé` inside the é (complete.rs).
#[test]
fn a_matrix_to_link_with_a_percent_before_e_acute_starts_an_edit() {
    replay_case("edit_marks", "matrix-to-percent-e-acute");
}

/// S-4: the OSC 11 colour `#aéaaa` was sliced inside the é (termquery.rs).
#[test]
fn a_background_colour_with_e_acute_is_refused() {
    replay_case("osc11", "hash-a-e-acute");
}

/// manage/address.rs: checked_room sliced `é` inside the é.
#[test]
fn a_room_id_that_starts_with_e_acute_is_refused() {
    replay_case("addresses", "e-acute");
}

/// Found by the differential fuzzer: a truncated known-size Cluster whose child element
/// declared a size past the Cluster's declared end was salvaged by `remux_salvage_bounded`
/// while rejected by `WebmOpusStream` (webm_opus.rs).
#[test]
fn webm_child_exceeding_known_parent_is_malformed() {
    replay_case("webm_opus", "child-exceeds-parent-cluster");
}
