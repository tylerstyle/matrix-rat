//! The pages for users name every key, every command and every setting. Here they are compared with
//! the tables of the program, in both directions: nothing is missing on a page, and it names nothing
//! that is not there.
//!
//! Only the tables of a page are read. What its sentences say is for the reader to compare.
//! `docs/KEYS.md` is compared here, `docs/SETTINGS.md` in `app/settings/kept.rs`, which knows what
//! each row of the settings menu writes into the file.

use std::collections::BTreeSet;
use std::path::Path;

use crate::keymap::{ACTIONS, Context, DEFAULT, VIM_EXTRA};

/// A row of a table: the heading above that, and the cells.
pub(crate) struct Row {
    pub(crate) under: String,
    pub(crate) cells: Vec<String>,
}

/// The rows of all tables of the page `docs/<name>`, without the head of each.
pub(crate) fn rows(name: &str) -> Vec<Row> {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs");
    let text = std::fs::read_to_string(docs.join(name)).unwrap();
    let mut rows = Vec::new();
    let mut under = String::new();
    // Whether the line under the head of a table was there.
    let mut below_the_head = false;
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix('#') {
            under = heading.trim_start_matches('#').trim().to_owned();
        }
        let row = line.trim().strip_prefix('|');
        let Some(row) = row.and_then(|row| row.strip_suffix('|')) else {
            below_the_head = false;
            continue;
        };
        if row.chars().all(|c| matches!(c, '-' | '|' | ':' | ' ')) && row.contains('-') {
            below_the_head = true;
        } else if below_the_head {
            rows.push(Row {
                under: under.clone(),
                cells: row.split('|').map(|cell| cell.trim().to_owned()).collect(),
            });
        }
    }
    rows
}

/// What stands in backticks in a cell: keys, commands and settings.
pub(crate) fn code(cell: &str) -> Vec<&str> {
    cell.split('`').skip(1).step_by(2).collect()
}

/// What only one of two lists has, as sentences about it.
pub(crate) fn compare<T: Ord>(
    program: &BTreeSet<T>,
    page: &BTreeSet<T>,
    missing: impl Fn(&T) -> String,
    stale: impl Fn(&T) -> String,
) {
    let mut wrong: Vec<String> = program.difference(page).map(missing).collect();
    wrong.extend(page.difference(program).map(stale));
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// The heading over the keys that hold in this place.
fn heading(context: Context) -> &'static str {
    match context {
        Context::Global => "Everywhere",
        Context::Sidebar => "Room list",
        Context::Timeline => "Messages",
        Context::Composer => "Message box",
    }
}

#[test]
fn the_page_of_keys_names_every_key_with_what_it_does() {
    let program: BTreeSet<_> = DEFAULT
        .iter()
        .map(|bound| {
            let spec = ACTIONS.iter().find(|spec| spec.action == bound.action);
            let name = spec.expect("a key is for an action of the table").name;
            (
                heading(bound.context),
                bound.label.to_string(),
                name.to_owned(),
            )
        })
        .collect();
    let rows = rows("KEYS.md");
    let mut page = BTreeSet::new();
    for context in Context::ALL {
        let under = heading(context);
        for row in rows.iter().filter(|row| row.under == under) {
            let [keys, _, actions] = row.cells.as_slice() else {
                panic!("docs/KEYS.md, {under}: a row has key, what it does and action");
            };
            let (keys, actions) = (code(keys), code(actions));
            // (A row without an action is about what a text field does by itself.)
            for (at, key) in keys.iter().enumerate() {
                match actions.as_slice() {
                    [] => {}
                    // Several keys for the same.
                    [action] => _ = page.insert((under, (*key).to_owned(), (*action).to_owned())),
                    all => {
                        assert_eq!(all.len(), keys.len(), "docs/KEYS.md, {under}: {all:?}");
                        page.insert((under, (*key).to_owned(), all[at].to_owned()));
                    }
                }
            }
        }
    }
    compare(
        &program,
        &page,
        |(under, key, action)| {
            format!(
                "docs/KEYS.md, table \"{under}\": write a row for `{key}`, which does `{action}`"
            )
        },
        |(under, key, action)| {
            format!(
                "docs/KEYS.md, table \"{under}\": take `{key}` for `{action}` out, or bind it in \
                 engine/src/keymap/defaults.rs"
            )
        },
    );
    // The short table at the top is made of the same keys.
    let short = rows.iter().filter(|row| row.under == "The ten that matter");
    for key in short.flat_map(|row| code(&row.cells[0])) {
        let bound = DEFAULT.iter().any(|bound| bound.label == key);
        assert!(bound, "docs/KEYS.md, \"The ten that matter\": no key {key}");
    }
}

#[test]
fn the_page_of_keys_names_every_command_that_has_no_key() {
    let program: BTreeSet<_> = ACTIONS
        .iter()
        .filter(|spec| !DEFAULT.iter().any(|bound| bound.action == spec.action))
        .map(|spec| {
            (
                spec.name.to_owned(),
                spec.default_context.config_name().to_owned(),
            )
        })
        .collect();
    let mut page = BTreeSet::new();
    let rows = rows("KEYS.md");
    for row in rows
        .iter()
        .filter(|row| row.under == "Actions without a key")
    {
        let place = code(&row.cells[2]).concat();
        for action in code(&row.cells[0]) {
            page.insert((action.to_owned(), place.clone()));
        }
    }
    compare(
        &program,
        &page,
        |(action, place)| {
            format!(
                "docs/KEYS.md, table \"Actions without a key\": write a row for `{action}`, which \
                 belongs under `{place}`"
            )
        },
        |(action, place)| {
            format!(
                "docs/KEYS.md, table \"Actions without a key\": `{action}` under `{place}` is no \
                 action without a key (engine/src/action/table.rs)"
            )
        },
    );
}

#[test]
fn the_page_of_keys_names_the_keys_of_the_vim_preset() {
    let program: BTreeSet<_> = VIM_EXTRA
        .iter()
        .map(|bound| (heading(bound.context).to_owned(), bound.label.to_string()))
        .collect();
    let mut page = BTreeSet::new();
    let rows = rows("KEYS.md");
    for row in rows.iter().filter(|row| row.under == "The vim preset") {
        for key in code(&row.cells[1]) {
            page.insert((row.cells[0].clone(), key.to_owned()));
        }
    }
    compare(
        &program,
        &page,
        |(place, key)| format!("docs/KEYS.md, \"The vim preset\", {place}: `{key}` is missing"),
        |(place, key)| format!("docs/KEYS.md, \"The vim preset\", {place}: there is no `{key}`"),
    );
}
