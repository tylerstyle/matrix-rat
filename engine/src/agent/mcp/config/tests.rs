use super::{NAME_ENV, agent_name, check_name};
use crate::agent::proto::MAX_AGENT_NAME;

#[test]
fn an_agents_name_is_short_and_cannot_end_its_own_signature() {
    assert_eq!(check_name("builder").unwrap(), "builder");
    assert_eq!(check_name("  matrix-claude 2 ").unwrap(), "matrix-claude 2");
    assert!(check_name(&"n".repeat(MAX_AGENT_NAME)).is_ok());
    for bad in [
        "",
        "   ",
        "a]b",
        "[a",
        "two\nlines",
        "esc\u{1b}[31m",
        "flip\u{202e}",
        &"n".repeat(MAX_AGENT_NAME + 1),
    ] {
        assert!(check_name(bad).is_err(), "{bad:?}");
    }
    for bad in UNSEEN_OR_QUOTING {
        assert!(check_name(bad).is_err(), "{bad:?}");
    }
    // Letters of any script, digits, signs and plain spaces between words are fine.
    for good in [
        "Zo\u{eb}",
        "\u{30d3}\u{30eb}\u{30c0}\u{30fc} 2",
        "build_agent-3.1 (b)",
        "a b c",
    ] {
        assert_eq!(check_name(good).unwrap(), good);
    }
}

/// Names that hold what cannot be seen (so that two names could look the same and
/// differ, or a name look empty), or what could end a quoted name.
const UNSEEN_OR_QUOTING: [&str; 21] = [
    "\u{200b}",
    "a\u{200b}b",
    "a\u{200c}b",
    "a\u{200d}b",
    "a\u{2060}b",
    "a\u{feff}b",
    "a\u{ad}b",
    "\u{2800}",
    "a\u{2800}b",
    "\u{3164}",
    "a\u{3164}b",
    "a\u{115f}b",
    "a\u{1160}b",
    "a\u{e0041}b",
    "a\u{e007f}b",
    "a\u{a0}b",
    "a\u{3000}b",
    "e\u{301}",
    "a\"b",
    "a`b",
    "a\\b",
];

#[test]
fn the_name_comes_from_the_command_line_first_and_from_the_environment_otherwise() {
    use std::ffi::OsStr;
    let env = |name: &'static str| Some(OsStr::new(name));
    // Both: the command line wins, and the environment is not even looked at.
    assert_eq!(
        agent_name(Some("builder"), env("other")).unwrap(),
        "builder"
    );
    assert_eq!(agent_name(Some("builder"), env("a]b")).unwrap(), "builder");
    // Only the command line; only the environment, trimmed like `--name`.
    assert_eq!(agent_name(Some("builder"), None).unwrap(), "builder");
    assert_eq!(
        agent_name(None, env("  reviewer 2 ")).unwrap(),
        "reviewer 2"
    );
    assert_eq!(
        agent_name(None, Some(OsStr::new(&"n".repeat(MAX_AGENT_NAME)))).unwrap(),
        "n".repeat(MAX_AGENT_NAME)
    );
    // Neither: said with both ways to give one.
    let told = agent_name(None, None).unwrap_err();
    assert!(told.contains("--name") && told.contains(NAME_ENV), "{told}");
    // A bad `--name` is refused whatever the environment holds.
    assert!(agent_name(Some("a]b"), env("builder")).is_err());
    assert!(agent_name(Some(""), env("builder")).is_err());
}

#[test]
fn a_name_from_the_environment_passes_the_same_check_as_one_from_the_command_line() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let too_long = "n".repeat(MAX_AGENT_NAME + 1);
    for bad in [
        "",
        "   ",
        "a]b",
        "[a",
        "] forged text\n[user",
        "two\nlines",
        "carriage\rreturn",
        "nul\0",
        "esc\u{1b}[31m",
        "flip\u{202e}",
        "line\u{2028}separator",
        too_long.as_str(),
    ]
    .into_iter()
    .chain(UNSEEN_OR_QUOTING)
    {
        // What one refuses the other refuses, and the message names the variable
        // without repeating the value.
        assert!(check_name(bad).is_err(), "{bad:?}");
        let told = agent_name(None, Some(OsStr::new(bad))).unwrap_err();
        assert!(told.starts_with(NAME_ENV), "{told}");
        assert!(bad.trim().is_empty() || !told.contains(bad), "{told}");
    }
    // What stands around a name is cut off like blanks around `--name`, a line break
    // at its end included: what is left is the name.
    assert_eq!(
        agent_name(None, Some(OsStr::new(" builder\u{2028}\n"))).unwrap(),
        "builder"
    );
    // Bytes that are no text are no name.
    let told = agent_name(None, Some(OsStr::from_bytes(b"build\xffer"))).unwrap_err();
    assert!(told.starts_with(NAME_ENV), "{told}");
}
