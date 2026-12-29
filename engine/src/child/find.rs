//! Finding a program on this machine: by its name on `PATH`, or from a command line that
//! the user wrote into a setting. Nothing is run; a program counts when it is an
//! executable file (a `stat`, no more).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Why a setting is no command to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BadCommand {
    /// It could not be split into words (a quote left open), or is no command at all.
    Unreadable,
    /// The program it names is not there, or cannot be run.
    Missing,
}

/// A command line of the user's own from a setting, as the program and its arguments:
/// split into words as a shell would (no shell runs it), its program looked up on `path`
/// (the `PATH` variable), unless it names a file (`~/bin/translate`, with `home` for
/// `~`).
///
/// The editor's command (`$EDITOR`) is not read here: it belongs to the shell the app was
/// started from, and is started as that shell would do it (`crate::editor`).
pub(crate) fn command_line(
    setting: &str,
    path: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<(PathBuf, Vec<String>), BadCommand> {
    let words = shlex::split(setting.trim()).ok_or(BadCommand::Unreadable)?;
    let (first, args) = words.split_first().ok_or(BadCommand::Unreadable)?;
    let program = if first.contains('/') {
        Some(expand_home(first, home)).filter(|named| is_executable(named))
    } else {
        find_on_path(first, path)
    }
    .ok_or(BadCommand::Missing)?;
    Ok((program, args.to_vec()))
}

/// `~/x` as a path in `home`; anything else as it is.
pub(crate) fn expand_home(text: &str, home: Option<&OsStr>) -> PathBuf {
    match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => Path::new(home).join(rest),
        _ => PathBuf::from(text),
    }
}

/// The first executable file called `name` in a folder of `path`. Relative folders
/// (and the empty entry, which means the current folder) are skipped.
pub(crate) fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::textcmd::tests::Dir;

    #[test]
    fn a_setting_is_split_like_a_shell_would_and_its_program_looked_up() {
        let bin = Dir::new("parse-bin");
        let home = Dir::new("parse-home");
        // Never run: a program that would leave a mark if it were.
        let mark = bin.0.join("ran");
        bin.file(
            "trans",
            &format!("#!/bin/sh\ntouch {}\n", mark.display()),
            0o755,
        );
        bin.file("notrun", "", 0o644);
        std::fs::create_dir(home.0.join("bin")).unwrap();
        home.file("bin/my tool", "", 0o755);
        let path = Some(bin.0.as_os_str());
        let home_dir = Some(home.0.as_os_str());

        let (program, args) =
            command_line(" trans -b ':{lang}' 'a b' c\\ d ", path, home_dir).unwrap();
        assert_eq!(program, bin.0.join("trans"));
        assert_eq!(args, ["-b", ":{lang}", "a b", "c d"]);
        let (program, args) = command_line("'~/bin/my tool' -q", None, home_dir).unwrap();
        assert_eq!(program, home.0.join("bin/my tool"));
        assert_eq!(args, ["-q"]);
        // What looks like shell syntax is a word.
        let (_, args) = command_line("trans ; rm -rf ~", path, home_dir).unwrap();
        assert_eq!(args, [";", "rm", "-rf", "~"]);

        assert_eq!(
            command_line("'unclosed", path, home_dir),
            Err(BadCommand::Unreadable)
        );
        assert_eq!(
            command_line("  ", path, home_dir),
            Err(BadCommand::Unreadable)
        );
        assert_eq!(
            command_line("nosuch -x", path, home_dir),
            Err(BadCommand::Missing)
        );
        assert_eq!(
            command_line("notrun", path, home_dir),
            Err(BadCommand::Missing)
        );
        assert_eq!(
            command_line("/no/such/tool", path, home_dir),
            Err(BadCommand::Missing)
        );
        assert_eq!(
            command_line("trans", None, home_dir),
            Err(BadCommand::Missing)
        );
        assert!(!mark.exists(), "nothing was run");
    }
}
