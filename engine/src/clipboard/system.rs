//! The clipboard on this machine: which tools the environment offers, asking them for a
//! picture ([`child::run`]), and the private temporary file it is written to.

use std::fs;
use std::future::{Future, pending};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{Failure, Kind, Request, TempPicture, Tool, check, choose, tools};
use crate::child::{self, Limit, PROGRAMS, Program, Ran};
use crate::paths::private_files::{self, Leftover, new_file, private_dir};
use crate::upload::FALLBACK_LIMIT;

/// How long the whole reading may take, both runs of the tool together. A clipboard
/// answers at once; one that does not belongs to a program that hangs.
const TIME_LIMIT: Duration = Duration::from_secs(5);
/// The list of what the clipboard offers is a few lines; more is not such a list.
const MAX_LIST: u64 = 64 * 1024;
/// How the names of pasted pictures start: what the sweep takes.
const PASTED: &str = "pasted-";

/// [`tools`] for the process's own environment.
pub fn tools_from_env() -> Vec<Tool> {
    tools(
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("DISPLAY").as_deref(),
    )
}

impl TempPicture {
    /// Writes `bytes` to a new file in `dir` (made if need be, owner-only), named after
    /// the time, such as `pasted-20261115-143012.png`: the name is what the room sees.
    fn create(dir: &Path, kind: Kind, bytes: &[u8]) -> io::Result<Self> {
        private_dir(dir)?;
        // In UTC: a local time would tell the room the sender's time zone.
        let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
        let (path, mut file) = new_file(|attempt| {
            dir.join(match attempt {
                0 => format!("{PASTED}{stamp}.{}", kind.extension()),
                n => format!("{PASTED}{stamp}-{}.{}", n + 1, kind.extension()),
            })
        })?;
        // Removed by `Drop` also if writing fails.
        let picture = Self { path };
        file.write_all(bytes)?;
        Ok(picture)
    }
}

impl Drop for TempPicture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Removes the pictures an earlier run left in `dir` (killed, or ended while one waited
/// to be sent), by our own names only.
pub fn remove_leftovers(dir: &Path) {
    private_files::remove_leftovers(dir, Leftover::Files, &[PASTED]);
}

/// Reads a picture from the clipboard with the tools of `request` and puts it into a file
/// in `dir`.
pub async fn paste(request: Request, dir: PathBuf) -> Result<TempPicture, Failure> {
    let time = PROGRAMS.limit(TIME_LIMIT);
    let (kind, picture) = read(&request, |argv, max| run_tool(argv, max, time)).await?;
    // Decoding it to be sure takes its time.
    tokio::task::spawn_blocking(move || keep(&dir, kind, &picture))
        .await
        .unwrap_or(Err(Failure::Failed))
}

/// Runs `argv` until it ends, it has written more than `max` bytes or `time` is over.
fn run_tool(argv: &[&str], max: u64, time: Limit) -> impl Future<Output = Ran> + use<> {
    let mut command = std::process::Command::new(argv.first().copied().unwrap_or_default());
    command.args(argv.iter().skip(1));
    let program = Program {
        command,
        input: None,
        output: Some(usize::try_from(max).unwrap_or(usize::MAX)),
    };
    child::run(program, time, pending())
}

/// Asks the tools of `request`, run by `run` (see [`run_tool`]), what the clipboard
/// offers, and then for the best kind of picture.
async fn read<F>(
    request: &Request,
    mut run: impl FnMut(&[&str], u64) -> F,
) -> Result<(Kind, Vec<u8>), Failure>
where
    F: Future<Output = Ran>,
{
    // The first tool that is installed is the one asked; a missing one is told about
    // only if no other is there.
    let mut missing = None;
    let mut listed = None;
    for &tool in &request.tools {
        let ran = run(tool.list(), MAX_LIST).await;
        if ran == Ran::NotStarted(io::ErrorKind::NotFound) {
            missing.get_or_insert(tool);
        } else {
            listed = Some((tool, ran));
            break;
        }
    }
    let Some((tool, list)) = listed else {
        return Err(missing.map_or(Failure::NoDesktop, Failure::Missing));
    };
    if list == Ran::TimedOut {
        return Err(Failure::TimedOut);
    }
    // The tools end with an error when nothing was copied; and no list of kinds is so long
    // that there is more of it than is read.
    let kind = list
        .answer()
        .and_then(|list| choose(&list))
        .ok_or(Failure::NoPicture)?;
    let most = request.limit.unwrap_or(FALLBACK_LIMIT);
    match run(&tool.read(kind), most).await {
        Ran::Ended {
            code: Some(0),
            wrote,
        } if wrote.is_empty() => Err(Failure::NoPicture),
        Ran::Ended {
            code: Some(0),
            wrote,
        } => Ok((kind, wrote)),
        Ran::TooMuch(_) => Err(Failure::TooLarge(request.limit)),
        Ran::TimedOut => Err(Failure::TimedOut),
        Ran::Ended { .. } | Ran::NotStarted(_) | Ran::Stopped => Err(Failure::Failed),
    }
}

/// Makes sure that `bytes` are a picture of `kind`, and puts them into a file in `dir`.
/// Slow (decoding).
fn keep(dir: &Path, kind: Kind, bytes: &[u8]) -> Result<TempPicture, Failure> {
    check(bytes, kind)?;
    TempPicture::create(dir, kind, bytes).map_err(|_| Failure::TempFile)
}

/// [`paste`] with a clipboard that is a function, and all of it at once.
#[cfg(test)]
pub fn paste_from(
    request: &Request,
    dir: &Path,
    mut clipboard: impl FnMut(&[&str], u64) -> Ran,
) -> Result<TempPicture, Failure> {
    use futures::FutureExt;
    let (kind, picture) = read(request, |argv, max| {
        std::future::ready(clipboard(argv, max))
    })
    .now_or_never()
    .expect("nothing is waited for")?;
    keep(dir, kind, &picture)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt;

    use image::ImageFormat;

    use super::*;
    use crate::child::Holds;
    use crate::child::testing::{notes_its_number, stop_for_longer_than, waits_for};
    use crate::clipboard::Done;
    use crate::upload::tests::Scratch;

    const MISSING: Ran = Ran::NotStarted(io::ErrorKind::NotFound);
    const FAILED: Ran = Ran::Ended {
        code: Some(1),
        wrote: Vec::new(),
    };

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        crate::images::demo_picture(width, height)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn request(tools: &[Tool], limit: Option<u64>) -> Request {
        Request {
            id: 1,
            tools: tools.to_vec(),
            limit,
        }
    }

    /// A clipboard that offers `list` and gives `content` for whatever is asked; what
    /// was run comes back in `ran`, with the bound it was given.
    struct Fake {
        list: Ran,
        content: Ran,
        ran: Vec<(Vec<String>, u64)>,
    }

    impl Fake {
        fn new(list: &str, content: Ran) -> Self {
            Self {
                list: Ran::well(list.as_bytes()),
                content,
                ran: Vec::new(),
            }
        }

        fn paste(&mut self, request: &Request, dir: &Path) -> Result<TempPicture, Failure> {
            paste_from(request, dir, |argv, max| {
                let argv_kept = argv.iter().map(|word| (*word).to_owned()).collect();
                self.ran.push((argv_kept, max));
                if argv.contains(&"--list-types") || argv.contains(&"TARGETS") {
                    self.list.clone()
                } else {
                    self.content.clone()
                }
            })
        }

        fn commands(&self) -> Vec<String> {
            self.ran.iter().map(|(argv, _)| argv.join(" ")).collect()
        }
    }

    #[test]
    fn the_desktops_own_commands_are_run() {
        let dir = Scratch::new("clip-commands");
        let mut fake = Fake::new("image/png", Ran::well(png(4, 3)));
        fake.paste(&request(&[Tool::WlPaste], None), &dir.0)
            .unwrap();
        assert_eq!(
            fake.commands(),
            [
                "wl-paste --list-types",
                "wl-paste --no-newline --type image/png"
            ]
        );
        let mut fake = Fake::new("TARGETS\nimage/png", Ran::well(png(4, 3)));
        fake.paste(&request(&[Tool::Xclip], None), &dir.0).unwrap();
        assert_eq!(
            fake.commands(),
            [
                "xclip -selection clipboard -t TARGETS -o",
                "xclip -selection clipboard -t image/png -o"
            ]
        );
    }

    #[test]
    fn a_picture_ends_in_a_private_file_that_goes_away() {
        let dir = Scratch::new("clip-file");
        let picture = png(40, 30);
        let mut fake = Fake::new("text/plain\nimage/png", Ran::well(picture.clone()));
        let file = fake
            .paste(
                &request(&[Tool::WlPaste, Tool::Xclip], Some(1_000_000)),
                &dir.0,
            )
            .unwrap();
        let path = file.path().to_owned();
        assert_eq!(path.parent(), Some(dir.0.as_path()));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("pasted-") && name.ends_with(".png"),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), picture);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        // The same second twice is two files.
        let other = fake
            .paste(&request(&[Tool::WlPaste], None), &dir.0)
            .unwrap();
        assert_ne!(other.path(), path);
        drop(file);
        assert!(!path.exists());
        assert!(other.path().exists());

        // A folder that is not there yet is made, for the owner only.
        let inner = dir.0.join("run");
        let file = fake
            .paste(&request(&[Tool::WlPaste], None), &inner)
            .unwrap();
        assert!(file.path().starts_with(&inner));
        let mode = fs::metadata(&inner).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        // A link to a folder is not taken for one (A6-14): the picture would be
        // written wherever it leads.
        let elsewhere = dir.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert_eq!(
            fake.paste(&request(&[Tool::WlPaste], None), &link)
                .unwrap_err(),
            Failure::TempFile
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // One that cannot be made is said so.
        let blocker = dir.0.join("blocker");
        fs::write(&blocker, "").unwrap();
        assert_eq!(
            fake.paste(&request(&[Tool::WlPaste], None), &blocker.join("x"))
                .unwrap_err(),
            Failure::TempFile
        );
    }

    #[test]
    fn a_clipboard_without_a_picture_says_so() {
        let dir = Scratch::new("clip-none");
        let tools = [Tool::WlPaste];
        // Only text on offer: the picture is not even asked for.
        let mut fake = Fake::new("text/plain\nUTF8_STRING", Ran::well(png(4, 3)));
        assert_eq!(
            fake.paste(&request(&tools, None), &dir.0).unwrap_err(),
            Failure::NoPicture
        );
        assert_eq!(fake.ran.len(), 1);
        // Nothing copied at all: the tools end with an error.
        for list in [FAILED, Ran::TooMuch(Vec::new())] {
            let mut fake = Fake::new("", Ran::well(png(4, 3)));
            fake.list = list;
            assert_eq!(
                fake.paste(&request(&tools, None), &dir.0).unwrap_err(),
                Failure::NoPicture
            );
        }
        // Offered, but nothing came.
        let mut fake = Fake::new("image/png", Ran::well(Vec::new()));
        assert_eq!(
            fake.paste(&request(&tools, None), &dir.0).unwrap_err(),
            Failure::NoPicture
        );
        assert_eq!(Failure::NoPicture.message(), "No picture in the clipboard");
        // A tool that fails while giving what it offered.
        let mut fake = Fake::new("image/png", FAILED);
        assert_eq!(
            fake.paste(&request(&tools, None), &dir.0).unwrap_err(),
            Failure::Failed
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_tool_names_what_to_install() {
        let dir = Scratch::new("clip-missing");
        let mut fake = Fake::new("image/png", Ran::well(png(4, 3)));
        fake.list = MISSING;
        let failure = fake
            .paste(&request(&[Tool::WlPaste, Tool::Xclip], None), &dir.0)
            .unwrap_err();
        assert_eq!(failure, Failure::Missing(Tool::WlPaste));
        assert_eq!(failure.message(), "Install wl-clipboard to paste pictures");
        assert_eq!(fake.ran.len(), 2);
        let failure = fake
            .paste(&request(&[Tool::Xclip], None), &dir.0)
            .unwrap_err();
        assert_eq!(failure.message(), "Install xclip to paste pictures");
        // No desktop at all.
        assert_eq!(
            fake.paste(&request(&[], None), &dir.0).unwrap_err(),
            Failure::NoDesktop
        );

        // Without wl-paste, xclip is asked (under XWayland it sees the clipboard too).
        let mut ran = Vec::new();
        let file = paste_from(
            &request(&[Tool::WlPaste, Tool::Xclip], None),
            &dir.0,
            |argv, _| {
                ran.push(argv[0].to_owned());
                match argv {
                    ["wl-paste", ..] => MISSING,
                    [.., "TARGETS", "-o"] => Ran::well(b"image/png"),
                    _ => Ran::well(png(4, 3)),
                }
            },
        );
        assert!(file.is_ok());
        assert_eq!(ran, ["wl-paste", "xclip", "xclip"]);
    }

    #[test]
    fn too_large_a_picture_is_refused_at_the_attachment_limit() {
        let dir = Scratch::new("clip-large");
        let tools = [Tool::WlPaste];
        // The tool is held to the server's limit, else to the one used for attaching.
        let mut fake = Fake::new("image/png", Ran::TooMuch(Vec::new()));
        let failure = fake
            .paste(&request(&tools, Some(1000)), &dir.0)
            .unwrap_err();
        assert_eq!(failure, Failure::TooLarge(Some(1000)));
        assert_eq!(fake.ran[1].1, 1000);
        assert_eq!(
            failure.message(),
            "The picture in the clipboard is too large: the server takes up to 1.0 kB"
        );
        let failure = fake.paste(&request(&tools, None), &dir.0).unwrap_err();
        assert_eq!(fake.ran[3].1, FALLBACK_LIMIT);
        assert!(
            failure.message().contains("100 MB is tried"),
            "{}",
            failure.message()
        );
        // The list of kinds has a small bound of its own.
        assert_eq!(fake.ran[0].1, MAX_LIST);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn a_clipboard_that_does_not_answer_in_time() {
        let dir = Scratch::new("clip-slow");
        let tools = [Tool::Xclip];
        let mut fake = Fake::new("image/png", Ran::TimedOut);
        let failure = fake.paste(&request(&tools, None), &dir.0).unwrap_err();
        assert_eq!(failure, Failure::TimedOut);
        assert_eq!(failure.message(), "The clipboard did not answer in time");
        let mut fake = Fake::new("", Ran::well(png(4, 3)));
        fake.list = Ran::TimedOut;
        assert_eq!(
            fake.paste(&request(&tools, None), &dir.0).unwrap_err(),
            Failure::TimedOut
        );
        assert_eq!(fake.ran.len(), 1);
    }

    /// Were its time to run on while the app is stopped (Ctrl-Z), the paste would say that
    /// the clipboard did not answer.
    #[tokio::test]
    async fn a_tool_run_as_the_app_stops_answers_when_it_is_back() {
        static OWN: Holds = Holds::new();
        let dir = Scratch::new("clip-hold");
        let (pid, go) = (dir.0.join("pid"), dir.0.join("go"));
        let script = format!(
            "{}\n{}\necho image/png",
            notes_its_number(&pid),
            waits_for(&go)
        );
        let time = Duration::from_secs(4);
        let (ran, ()) = tokio::join!(
            run_tool(&["sh", "-c", &script], MAX_LIST, OWN.limit(time)),
            stop_for_longer_than(time, &OWN, &pid, &go)
        );
        assert_eq!(ran, Ran::well(b"image/png\n"));
    }

    #[test]
    fn what_is_not_a_picture_of_its_kind_is_refused() {
        let dir = Scratch::new("clip-fake");
        let tools = [Tool::WlPaste];
        let picture = png(40, 30);
        // A header that claims a picture of absurd size: never decoded.
        let mut absurd = picture[..33].to_vec();
        absurd[16..24].copy_from_slice(&[0x00, 0x00, 0x7f, 0xff, 0x00, 0x00, 0x7f, 0xff]);
        for (list, content) in [
            ("image/png", b"<html>not a picture</html>".to_vec()),
            // Says JPEG, is a PNG.
            ("image/jpeg", picture.clone()),
            // Cut off after its header.
            ("image/png", picture[..60].to_vec()),
            ("image/png", absurd),
            ("image/gif", b"GIF89a".to_vec()),
        ] {
            let mut fake = Fake::new(list, Ran::well(content));
            let failure = fake.paste(&request(&tools, None), &dir.0).unwrap_err();
            assert_eq!(failure, Failure::NotAPicture, "{list}");
        }
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        // The real thing in another of the kinds.
        let mut gif = Vec::new();
        crate::images::demo_picture(8, 8)
            .write_to(&mut Cursor::new(&mut gif), ImageFormat::Gif)
            .unwrap();
        let mut fake = Fake::new("image/gif", Ran::well(gif));
        let file = fake.paste(&request(&tools, None), &dir.0).unwrap();
        assert!(file.path().to_str().unwrap().ends_with(".gif"));
    }

    /// A6-14: the pictures a killed run left are swept, by our names only.
    #[test]
    fn leftover_pictures_are_swept_and_nothing_else() {
        let dir = Scratch::new("clip-sweep");
        fs::write(dir.0.join("pasted-20261115-143012.png"), b"x").unwrap();
        fs::write(dir.0.join("pasted-20261115-143012-2.gif"), b"x").unwrap();
        fs::write(dir.0.join("notes.txt"), b"keep").unwrap();
        fs::create_dir(dir.0.join("pasted-dir")).unwrap();
        remove_leftovers(&dir.0);
        let mut names: Vec<String> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["notes.txt", "pasted-dir"]);
        // A folder that is not there is fine, and a link to one is not followed.
        remove_leftovers(&dir.0.join("none"));
        let elsewhere = Scratch::new("clip-sweep-elsewhere");
        fs::write(elsewhere.0.join("pasted-20261115-143012.png"), b"x").unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&elsewhere.0, &link).unwrap();
        remove_leftovers(&link);
        assert_eq!(fs::read_dir(&elsewhere.0).unwrap().count(), 1);
    }

    #[test]
    fn nothing_of_the_clipboard_or_the_file_is_in_debug_output() {
        let dir = Scratch::new("clip-debug");
        let mut fake = Fake::new("image/png", Ran::well(png(4, 3)));
        let done = Done {
            id: 7,
            result: fake.paste(&request(&[Tool::WlPaste], None), &dir.0),
        };
        let debug = format!("{done:?}");
        assert!(!debug.contains("pasted") && !debug.contains('/'), "{debug}");
    }
}
