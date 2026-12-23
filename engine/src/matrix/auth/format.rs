//! matrix-rat's own mark of the form a profile's session and stores are kept in: in
//! `<data>/format` on this system, in `mr.format` in the browser. The SDK's stores check
//! their own versions unevenly (its SQLite crypto store opens a newer schema), so an
//! older matrix-rat could open what a newer one wrote, and a session file of a newer
//! form would read as damaged and lead to a new login. With the mark, an older build
//! stops at start, changes nothing, offers no login, and names the version to use.
//!
//! The mark is written after a good open (a restore, a login). A start stops at a newer
//! one while anything of the profile is there (and offers no login), so a good open only
//! meets one that speaks for nothing, and writes over it.
//! Its shape stays what it is, whatever later builds keep beside it: a JSON object with
//! `format` (a number) and, optionally, `since` (the version to use).

use serde::Deserialize;

/// The form this build keeps a profile in. 1: matrix-rat 1.8 (matrix-sdk 0.20). 2: since
/// 1.9 (matrix-sdk 0.21), whose state store saves an invitation without a time, which
/// 0.20 cannot read back: one such room and its store does not open.
pub(crate) const FORMAT: u32 = 2;
/// The first matrix-rat that keeps it so: what an older one tells the user to use.
const FORMAT_SINCE: &str = "1.9.0";
/// A mark longer than this is not ours.
pub(crate) const MOST: usize = 256;

#[derive(Deserialize)]
struct Mark {
    format: u32,
    #[serde(default)]
    since: Option<String>,
}

/// The mark this build writes.
pub(crate) fn mark() -> String {
    format!(r#"{{"format":{FORMAT},"since":"{FORMAT_SINCE}"}}"#)
}

/// What a mark found means for this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    /// None, ours, an older one, or one that cannot be read: this build may open the
    /// profile, and writes its own mark after a good open (`due`: there is none of this
    /// build's form yet).
    Usable { due: bool },
    /// A newer matrix-rat's: the version to use (digits and dots only), if it named one.
    Newer(Option<String>),
}

/// Reads a mark (`None`: there is none).
pub(crate) fn read(text: Option<&str>) -> Found {
    let Some(text) = text else {
        return Found::Usable { due: true };
    };
    if text.len() > MOST {
        return Found::Usable { due: true };
    }
    match serde_json::from_str::<Mark>(text) {
        Ok(mark) if mark.format > FORMAT => {
            let since = mark.since.as_deref().map(str::trim).filter(|since| {
                !since.is_empty()
                    && since.len() <= 32
                    && since.chars().all(|c| c.is_ascii_digit() || c == '.')
            });
            Found::Newer(since.map(str::to_owned))
        }
        Ok(mark) => Found::Usable {
            due: mark.format < FORMAT,
        },
        Err(_) => Found::Usable { due: true },
    }
}

/// What the login screen and `serve` say of a newer matrix-rat's profile.
pub(crate) fn newer_reason(since: Option<&str>) -> String {
    match since {
        Some(since) => format!(
            "This profile was last used by a newer matrix-rat, which keeps it in a form \
             this one cannot read: use matrix-rat {since} or newer."
        ),
        None => "This profile was last used by a newer matrix-rat, which keeps it in a form \
                 this one cannot read: use that newer version."
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_mark_stops_this_build_and_names_the_version_to_use() {
        assert_eq!(read(None), Found::Usable { due: true });
        assert_eq!(read(Some(&mark())), Found::Usable { due: false });
        assert_eq!(
            read(Some(r#"{"format":0,"since":"1.0.0"}"#)),
            Found::Usable { due: true }
        );
        // A profile of 1.8: opened, and marked anew after it.
        assert_eq!(
            read(Some(r#"{"format":1,"since":"1.8.0"}"#)),
            Found::Usable { due: true }
        );
        assert_eq!(read(Some("not json")), Found::Usable { due: true });
        let next = FORMAT + 1;
        let newer = read(Some(&format!(r#"{{"format":{next},"since":"2.1.0"}}"#)));
        assert_eq!(newer, Found::Newer(Some("2.1.0".to_owned())));
        assert!(newer_reason(Some("2.1.0")).contains("use matrix-rat 2.1.0 or newer"));
        // What it names is only digits and dots: nothing else goes on screen.
        assert_eq!(
            read(Some(&format!(
                r#"{{"format":{next},"since":"\u001b[2J evil"}}"#
            ))),
            Found::Newer(None)
        );
        assert_eq!(
            read(Some(&format!(r#"{{"format":{next}}}"#))),
            Found::Newer(None)
        );
        let long = format!(r#"{{"format":{next},"since":"{}"}}"#, "9".repeat(400));
        assert_eq!(read(Some(&long)), Found::Usable { due: true });
        assert!(newer_reason(None).contains("use that newer version"));
    }
}
