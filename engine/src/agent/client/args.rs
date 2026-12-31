//! The checks of what stands on the command line of the commands (`commands.rs`) and of the MCP
//! server, before anything is asked of a `serve`. Each gives what was meant, or a complaint for the
//! user.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agent::keep::Folder;
use crate::agent::proto;
use crate::agent::take::{self, Folders, Taken};

/// Checks a `--room` argument; the complaint is for the user.
pub fn check_room_arg(room: &str) -> Result<(), String> {
    proto::check_room(room).map_err(|_| {
        format!(
            "--room needs a room id, a room name or a room address (at most {} bytes)",
            proto::MAX_ROOM
        )
    })
}

/// Checks a `--from` argument.
pub fn check_from_arg(from: &str) -> Result<(), String> {
    match matrix_sdk::ruma::UserId::parse(from) {
        Ok(_) if from.starts_with('@') => Ok(()),
        _ => Err("--from needs a full Matrix user id, like @you:example.org".to_owned()),
    }
}

/// Checks every `--from` (it may be given once for each account of the user). The
/// same account twice is refused: more likely a slip where another one was meant
/// than something to pass over.
pub fn check_from_args(from: &[String]) -> Result<(), String> {
    for (at, user) in from.iter().enumerate() {
        check_from_arg(user)?;
        if from[..at].contains(user) {
            return Err("--from names the same account twice".to_owned());
        }
    }
    Ok(())
}

/// Checks the argument of `download`, the id of an event.
pub fn check_event_arg(event_id: &str) -> Result<(), String> {
    proto::check_event("event_id", event_id).map_err(|_| {
        "download needs the id of a message, like $abc…, as `read` prints it".to_owned()
    })
}

/// Checks the `--reply-to` of a `send-file`.
pub fn check_reply_arg(event_id: &str) -> Result<(), String> {
    proto::check_event("reply_to", event_id).map_err(|_| {
        "--reply-to needs the id of a message, like $abc…, as `read` prints it".to_owned()
    })
}

/// Checks the `--caption` of a `send-file`.
pub fn check_caption_arg(caption: &str) -> Result<(), String> {
    proto::check_caption(None, Some(caption)).map_err(|_| {
        format!(
            "--caption needs some text, at most {} bytes",
            proto::MAX_TEXT
        )
    })
}

/// Reads the file of a `send-file`.
pub fn file_arg(path: &Path) -> Result<Taken, String> {
    take::file(path).map_err(|why| format!("nothing was sent: {}", why.message()))
}

/// Opens the folders of `--send-dir`, which all have to be there; `None` without one.
pub fn send_folders_arg(dirs: &[PathBuf]) -> Result<Option<Arc<Folders>>, String> {
    if dirs.is_empty() {
        return Ok(None);
    }
    Folders::open(dirs)
        .map(|folders| Some(Arc::new(folders)))
        .map_err(|why| format!("--send-dir: {why}"))
}

/// Opens the folder of a `--dir` or `--media-dir`, which has to be there.
pub fn folder_arg(option: &str, dir: &Path) -> Result<Arc<Folder>, String> {
    Folder::open(dir)
        .map(Arc::new)
        .map_err(|why| format!("{option}: {why}"))
}

/// The text of a `send`: the words of the command line, or with `-` what standard
/// input holds (without the line end a shell adds).
pub fn text_arg(words: &[String], stdin: &mut impl std::io::Read) -> Result<String, String> {
    use std::io::Read as _;
    let refused = || {
        format!(
            "send needs some text, at most {} bytes (as words, or `-` to read it \
             from standard input)",
            proto::MAX_TEXT
        )
    };
    let text = if words.len() == 1 && words[0] == "-" {
        let mut bytes = Vec::new();
        stdin
            .take(proto::MAX_TEXT as u64 + 2)
            .read_to_end(&mut bytes)
            .map_err(|err| format!("could not read the text from standard input: {err}"))?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        // Too long first: where the reading stopped, a character may be cut in two.
        if bytes.len() > proto::MAX_TEXT {
            return Err(refused());
        }
        String::from_utf8(bytes)
            .map_err(|_| "the text on standard input is not UTF-8".to_owned())?
    } else {
        words.join(" ")
    };
    proto::check_text(&text).map_err(|_| refused())?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::client::tests::accounts;

    #[test]
    fn arguments_are_checked_before_anything_is_sent() {
        assert!(check_room_arg("Agents").is_ok());
        assert!(check_room_arg("!room:example.org").is_ok());
        assert!(check_room_arg("  ").is_err());
        assert!(check_room_arg(&"r".repeat(proto::MAX_ROOM + 1)).is_err());
        assert!(check_from_arg("@you:example.org").is_ok());
        for bad in ["", "you", "you:example.org", "@you", "#room:example.org"] {
            assert!(check_from_arg(bad).is_err(), "{bad}");
        }

        assert!(check_event_arg("$event:example.org").is_ok());
        for bad in ["", "event", "$", "!room:example.org", "$a b", "$a\u{1b}"] {
            assert!(check_event_arg(bad).is_err(), "{bad:?}");
        }
        let told = folder_arg("--dir", Path::new("/nowhere/files")).unwrap_err();
        assert!(
            told.starts_with("--dir: ") && !told.contains("nowhere"),
            "{told}"
        );
        assert!(check_reply_arg("$event").is_ok());
        assert!(check_reply_arg("event").unwrap_err().contains("--reply-to"));
        assert!(check_caption_arg("a **chart**").is_ok());
        for bad in [" \u{200b}", &"x".repeat(proto::MAX_TEXT + 1)] {
            assert!(check_caption_arg(bad).unwrap_err().contains("--caption"));
        }
        assert!(send_folders_arg(&[]).unwrap().is_none());
        for told in [
            send_folders_arg(&["/nowhere/files".into()]).unwrap_err(),
            file_arg(Path::new("/nowhere/a.txt")).unwrap_err(),
        ] {
            assert!(!told.contains("nowhere"), "{told}");
        }

        let words =
            |words: &[&str]| -> Vec<String> { words.iter().map(|w| (*w).to_owned()).collect() };
        let mut none = std::io::empty();
        assert_eq!(
            text_arg(&words(&["two", "words"]), &mut none).unwrap(),
            "two words"
        );
        assert!(text_arg(&[], &mut none).is_err());
        assert!(text_arg(&words(&["  "]), &mut none).is_err());
        // A dash among words is a dash.
        assert_eq!(text_arg(&words(&["a", "-"]), &mut none).unwrap(), "a -");
        // Alone it means standard input, whose last line end is the shell's.
        let mut piped = "line one\nline two\n".as_bytes();
        assert_eq!(
            text_arg(&words(&["-"]), &mut piped).unwrap(),
            "line one\nline two"
        );
        let mut empty = "\n".as_bytes();
        assert!(text_arg(&words(&["-"]), &mut empty).is_err());
        let mut binary: &[u8] = &[0xff, 0xfe];
        assert!(text_arg(&words(&["-"]), &mut binary).is_err());
        // Too long is refused, and no more than that is read.
        let long = "x".repeat(proto::MAX_TEXT * 4);
        let mut source = long.as_bytes();
        assert!(text_arg(&words(&["-"]), &mut source).is_err());
        assert!(source.len() >= proto::MAX_TEXT * 2, "read too far");
        // Also when what is read ends in the middle of a character.
        let long = format!("{}ü and more", "x".repeat(proto::MAX_TEXT + 1));
        let told = text_arg(&words(&["-"]), &mut long.as_bytes()).unwrap_err();
        assert!(told.contains("at most"), "{told}");
        let fits = format!("{}\n", "x".repeat(proto::MAX_TEXT));
        assert_eq!(
            text_arg(&words(&["-"]), &mut fits.as_bytes())
                .unwrap()
                .len(),
            proto::MAX_TEXT
        );
    }

    #[test]
    fn from_given_several_times_is_checked_each_time() {
        assert!(check_from_args(&[]).is_ok());
        assert!(check_from_args(&accounts(&["@you:example.org"])).is_ok());
        assert!(check_from_args(&accounts(&["@you:example.org", "@you:beeper.example"])).is_ok());
        for bad in [
            &["@you:example.org", ""][..],
            &["", "@you:example.org"],
            &["@you:example.org", "you"],
            &["@you:example.org", "#room:example.org"],
            &["@you:example.org", "@you:example.org"],
            &["@a:example.org", "@b:example.org", "@a:example.org"],
        ] {
            assert!(check_from_args(&accounts(bad)).is_err(), "{bad:?}");
        }
        // The same account twice is said so, without naming it.
        let told =
            check_from_args(&accounts(&["@you:example.org", "@you:example.org"])).unwrap_err();
        assert!(
            told.contains("twice") && !told.contains("example"),
            "{told}"
        );
    }
}
