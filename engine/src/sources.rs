//! The source files of the program, for tests that count something in them.
//!
//! They are found as the compiler finds them, from one `mod` line to the next. So a file that is
//! divided later is still read whole, and what is only compiled for the tests is left out,
//! wherever it stands.

use std::path::{Path, PathBuf};

/// Each file by its place under `src`, and what it holds without the tests at its end.
pub(crate) fn of_the_program() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    let mut open = vec![(src.join("lib.rs"), src.clone())];
    while let Some((path, below)) = open.pop() {
        let text = std::fs::read_to_string(&path).unwrap();
        let code = without_tests(&text);
        for name in modules(code) {
            open.push(place(&below, name));
        }
        let name = path.strip_prefix(&src).unwrap().to_str().unwrap();
        found.push((name.replace('\\', "/"), code.to_owned()));
    }
    found.sort();
    found
}

/// The file of a module, and the folder of those that it declares itself.
fn place(folder: &Path, name: &str) -> (PathBuf, PathBuf) {
    let below = folder.join(name);
    let file = folder.join(format!("{name}.rs"));
    if file.exists() {
        (file, below)
    } else {
        (below.join("mod.rs"), below)
    }
}

/// Up to the tests that stand in the file itself.
fn without_tests(text: &str) -> &str {
    let tests = ["mod tests {", "pub(super) mod tests {"];
    let end = tests
        .iter()
        .find_map(|begin| text.find(&format!("\n#[cfg(test)]\n{begin}")));
    &text[..end.unwrap_or(text.len())]
}

/// The modules with files of their own, but for those that only tests and fuzzers have.
fn modules(code: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut only_tests = false;
    for line in code.lines() {
        if let Some(when) = line.strip_prefix("#[cfg(") {
            let when = when.strip_prefix("all(").unwrap_or(when);
            // (What the browser's build has, too, is of the program.)
            only_tests |= when.starts_with("test") || when.starts_with("any(test, feature");
        } else if !line.starts_with("#[") && !line.starts_with("//") {
            let words = line.strip_suffix(';').unwrap_or_default();
            let name = words.rsplit_once("mod ").filter(|(before, _)| {
                before.is_empty() || before.starts_with("pub") && !before.contains(['=', '{'])
            });
            if let Some((_, name)) = name.filter(|_| !only_tests) {
                found.push(name);
            }
            only_tests = false;
        }
    }
    found
}

#[test]
fn a_module_is_found_however_it_is_declared() {
    let code = "mod a;\npub mod b;\npub(crate) mod c;\n#[cfg(test)]\nmod no;\n#[cfg(unix)]\nmod d;\n\
        #[cfg(any(test, feature = \"fuzzing\"))]\n#[rustfmt::skip]\npub mod neither;\n\
        #[cfg(all(test, not(target_family = \"wasm\")))]\nmod nor;\n\
        #[cfg(any(test, target_family = \"wasm\"))]\nmod g;\nmod e {\n}\nuse x::mod_f;\n";
    assert_eq!(modules(code), ["a", "b", "c", "d", "g"]);
}

#[test]
fn the_files_in_folders_are_found_and_no_tests() {
    let files = of_the_program();
    let has = |name: &str| files.iter().any(|(file, _)| file == name);
    for name in [
        "lib.rs",
        "app.rs",
        "app/drafts.rs",
        "app/drafts/last.rs",
        "ui/mod.rs",
    ] {
        assert!(has(name), "{name}");
    }
    for name in ["app/tests.rs", "app/fresh.rs", "ui/tests.rs", "sources.rs"] {
        assert!(!has(name), "{name}");
    }
    assert!(files.iter().all(|(_, code)| !code.contains("\n#[test]")));
}
