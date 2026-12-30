//! The window that a run opens at its start, by the number in its first byte.
//!
//! Runs are kept for years: the ones that found something stand in this module's tests and in
//! `fuzz/regressions/app_events/`. Each has to open the same window for ever, or it goes on being
//! played and looks at something else. So the numbers have a list of their own, whatever the order
//! in the inventory is.

use crate::app::inventory::{Fixture, extra_sweep_fixtures, fixtures};

/// Windows of the inventory in a state the app does not get into by itself: they edit a
/// row that has no field. The runs get to the real ones with their keys.
#[cfg(test)]
const NEVER_SO: [&str; 2] = ["settings editing", "room info editing"];

/// The windows of the inventory. Number 1 is the first. A new one goes to the end, and one that is
/// no more leaves its line to another that is new.
#[rustfmt::skip]
const WINDOWS: &[&str] = &[
    "login idle",
    "login busy",
    "login code",
    "login code digits",
    "login code approve",
    "login code keys",
    "login code keys asked",
    "login code ended",
    "recovery idle",
    "recovery busy",
    "verify status",
    "verify set-up running",
    "verify compare flow",
    "settings browse",
    "keybinds browse",
    "keybinds capture",
    "keybinds conflict",
    "new choose",
    "new sub-stage back to choose",
    "new preview from browse",
    "room info main",
    "room info ban prompt",
    "room info role chooser",
    "room info setting view",
    "room info spaces of a join rule",
    "room info listing question",
    "room info confirm",
    "room info filter",
    "room info addresses confirm delete",
    "user info idle",
    "user info ban prompt",
    "user info role chooser",
    "user info confirm",
    "user info busy",
    "own profile idle",
    "own profile busy",
    "details facts",
    "details source",
    "emoji picker",
    "palette",
    "palette picker",
    "find in room",
    "global search",
    "context menu",
    "ignored users",
    "report form",
    "pinned popup",
    "reason confirm",
    "sessions list",
    "sessions rename",
    "sessions sign out",
    "sessions grant asking",
    "sessions grant refused",
    "sessions grant code",
    "sessions grant digits",
    "sessions grant approve",
    "sessions grant done",
    "sessions grant ended",
    "keys status",
    "keys export",
    "keys import",
    "keys set up recovery",
    "keys set up recovery hint",
    "keys set up recovery busy",
    "keys set up recovery password",
    "keys recovery key",
    "keys catch messages",
    "keys catch messages offer",
    "keys recovery key saving",
    "poll form",
    "poll vote",
    "stickers",
    "threads",
    "keywords",
    "keywords confirm",
    "identities",
    "doctor",
    "crash note",
    "saved list",
    "saved remind form",
    "saved remind form from list",
    "collect archive asking",
    "gallery list",
    "toast details popup",
    "help overlay",
    "picture viewer",
    "extra: room info populated",
    "extra: room info member selected",
    "extra: room info permissions",
    "extra: room info permissions no details",
    "extra: room info upgrade confirm",
    "extra: room info join rule",
    "extra: room info join spaces populated",
    "extra: room info guest access",
    "extra: room info history",
    "extra: room info picture",
    "extra: room info addresses populated",
    "extra: room info addresses confirm populated",
    "extra: sessions list populated",
    "extra: verify compare flow emoji",
    "extra: new create",
    "extra: new browse",
    "extra: login error",
    "extra: login reauth password",
    "extra: login reauth browser",
    "extra: verify setup password",
    "extra: verify keys missing",
    "extra: sessions sign out password",
    "extra: poll form many answers",
    "extra: verify in place of the password",
    "extra: verify in place of the recovery key",
    "extra: keys new recovery key",
    "extra: keys new recovery key asked again",
    "extra: new chat starting",
    "extra: new chat starting asked again",
    "extra: new chat not started",
    "quick reactions",
    "extra: room info encrypt confirm",
    "extra: new space",
    "extra: invite",
    "extra: summary",
];

/// The window with this number; none for 0. The numbers past the end begin again at the first, so
/// that the fuzzer has a window for every byte.
pub(super) fn by_number(number: u8) -> Option<Fixture> {
    let at = usize::from(number).checked_sub(1)? % WINDOWS.len();
    let name = WINDOWS.get(at)?;
    let mut all = fixtures().into_iter().chain(extra_sweep_fixtures());
    all.find(|window| window.name == *name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::random::KNOWN;
    use crate::app::random::tests::{SETTLED, from_hex};
    use crate::ui::rows_in_view::none;

    #[test]
    fn every_window_of_the_inventory_has_a_number() {
        let all = fixtures().into_iter().chain(extra_sweep_fixtures());
        let there: Vec<_> = all.map(|window| window.name).collect();
        let mut wrong = Vec::new();
        for name in &there {
            match WINDOWS.iter().filter(|it| *it == name).count() {
                0 if NEVER_SO.contains(name) => {}
                1 => {}
                0 => wrong.push(format!(
                    "the random runs never open the window `{name}`: write it at the END of \
                     `WINDOWS` in engine/src/app/random/windows.rs (in the middle it would change \
                     what the stored runs open)"
                )),
                _ => wrong.push(format!("`{name}` is in `WINDOWS` twice")),
            }
        }
        for (at, name) in WINDOWS.iter().enumerate() {
            if !there.contains(name) {
                wrong.push(format!(
                    "`{name}`, number {} in `WINDOWS` in engine/src/app/random/windows.rs, is not \
                     in the inventory any more. If it only has a new name, write that there. If it \
                     is gone, put a new window in its line (taken out, it would change what the \
                     stored runs open), and take the runs with this number out of `KNOWN` and \
                     `SETTLED` in engine/src/app/random.rs",
                    at + 1
                ));
            }
        }
        none(&wrong);
    }

    /// A number past the end is another window as soon as there is a new one.
    #[test]
    fn every_stored_run_names_its_window_by_the_number_in_the_list() {
        let known = KNOWN.iter().map(|known| known.run);
        let settled = SETTLED.iter().flat_map(|(_, runs)| runs.iter().copied());
        let mut wrong: Vec<_> = known
            .chain(settled)
            .filter(|run| past_the_end(from_hex(run).first()))
            .map(|run| format!("the run {run} in engine/src/app/random.rs"))
            .collect();
        for path in crate::fuzz_regressions::cases("regressions", "app_events") {
            let run = std::fs::read(&path).unwrap();
            if past_the_end(run.first()) {
                wrong.push(format!("the case {}", path.display()));
            }
        }
        for run in &mut wrong {
            run.push_str(&format!(
                " opens its window by a number past the end of `WINDOWS`, which changes with the \
                 next window. Take the length of the list from its first byte until it is not \
                 greater than that: the length as the run was found, which may have been less than \
                 the {} of today. The name of the case tells whether it is the right window",
                WINDOWS.len()
            ));
        }
        none(&wrong);
    }

    fn past_the_end(number: Option<&u8>) -> bool {
        number.is_some_and(|number| usize::from(*number) > WINDOWS.len())
    }
}
