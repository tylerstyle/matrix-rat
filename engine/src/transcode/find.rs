//! Finding ffmpeg on this machine: on `PATH`, and asked once what it can do. It is the one
//! program that is run to be found, as it is built with and without what a conversion
//! needs.

use std::fs;
use std::future::pending;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use tokio::task::spawn_blocking;

use super::{Converter, Found, lists};
use crate::child::{self, Limit, PROGRAMS, Program};
use crate::locks::lock_or_recover;

/// How long ffmpeg may take to list its encoders or its filters.
const ASK_LIMIT: Duration = Duration::from_secs(10);
/// The most such a list may be; ffmpeg's are some tens of kilobytes.
const LIST_MAX: usize = 1 << 20;

/// What the ffmpeg at a path can do, asked once and kept: whether it has libx264, and
/// whether it has both `zscale` and `tonemap`.
#[derive(Clone)]
struct Asked {
    program: PathBuf,
    h264: bool,
    tone_map: bool,
    /// It listed its filters: else it is asked again next time, as a list that did not
    /// come in time says nothing of what it has.
    filters_listed: bool,
}

/// The last ffmpeg asked. Another one (installed meanwhile, or a system update that
/// points the same name at a new one) is asked again.
static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// The ffmpeg on this process's `PATH` that can convert, or what was found instead.
/// Runs it (twice, the first time) to ask.
pub(super) async fn converter_here() -> Result<Converter, Found> {
    let program = spawn_blocking(ffmpeg_here)
        .await
        .ok()
        .flatten()
        .ok_or(Found::NoFfmpeg)?;
    let known = lock_or_recover(&ASKED)
        .clone()
        .filter(|asked| asked.program == program && asked.filters_listed);
    let asked = match known {
        Some(asked) => asked,
        None => {
            // Not kept if ffmpeg did not answer: it is asked again next time.
            let asked = ask(&program, || PROGRAMS.limit(ASK_LIMIT))
                .await
                .ok_or(Found::NoH264)?;
            *lock_or_recover(&ASKED) = Some(asked.clone());
            asked
        }
    };
    if asked.h264 {
        Ok(Converter::new(program, asked.tone_map))
    } else {
        Err(Found::NoH264)
    }
}

/// The ffmpeg on this process's `PATH`: the program itself, not the link to it that `PATH`
/// holds. Blocking.
fn ffmpeg_here() -> Option<PathBuf> {
    let found = child::find_on_path("ffmpeg", std::env::var_os("PATH").as_deref())?;
    Some(fs::canonicalize(&found).unwrap_or(found))
}

/// What converting comes to here, for `matrix-rat doctor`, which has no async threads and
/// nothing else to do. Runs ffmpeg (see [`converter_here`]).
#[expect(
    clippy::disallowed_methods,
    reason = "the command line waits for its answer; there is no interface to hold up"
)]
pub fn found_here() -> Found {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => runtime
            .block_on(converter_here())
            .map_or_else(|found| found, |converter| converter.found()),
        Err(_) => Found::NoFfmpeg,
    }
}

/// Asks `program` for its encoders and its filters, each within a time from `limit`;
/// `None` if it did not answer.
async fn ask(program: &Path, limit: impl Fn() -> Limit) -> Option<Asked> {
    let encoders = list(program, "-encoders", limit()).await?;
    let filters = list(program, "-filters", limit()).await;
    let has = |name| {
        filters
            .as_deref()
            .is_some_and(|filters| lists(filters, name))
    };
    Some(Asked {
        program: program.to_owned(),
        h264: lists(&encoders, "libx264"),
        tone_map: has("zscale") && has("tonemap"),
        filters_listed: filters.is_some(),
    })
}

/// What `program` answers when asked for the list `what`, if it does.
async fn list(program: &Path, what: &str, limit: Limit) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.args(["-hide_banner", what]);
    let program = Program {
        command,
        input: None,
        output: Some(LIST_MAX),
    };
    let ran = child::run(program, limit, pending()).await;
    Some(String::from_utf8_lossy(&ran.answer()?).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child::Holds;
    use crate::child::testing::{notes_its_number, stop_for_longer_than, waits_for};
    use crate::upload::tests::Scratch;

    /// A stand-in for ffmpeg that does `body` when it is asked something (`$2`). A shell
    /// writes it: had this program the file open for writing, another test starting a
    /// program just then could make it one that cannot be run yet.
    async fn fake(dir: &Scratch, body: &str) -> PathBuf {
        let program = dir.0.join("ffmpeg");
        let written = tokio::process::Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" > \"$0\" && chmod 700 \"$0\""])
            .arg(&program)
            .arg(format!("#!/bin/sh\n{body}\n"))
            .status()
            .await
            .unwrap();
        assert!(written.success());
        program
    }

    #[tokio::test]
    async fn ffmpeg_is_asked_for_its_encoder_and_its_filters() {
        let dir = Scratch::new("ffmpeg-asked");
        let limit = || PROGRAMS.limit(crate::child::testing::WAIT);
        let encoders = "echo ' V....D libx264  H.264'";
        let filters = "echo ' .S. zscale V->V x'; echo ' .S. tonemap V->V x'";
        for (encoders, filters, h264, tone_map, filters_listed) in [
            (encoders, filters, true, true, true),
            (encoders, "echo ' .S. zscale V->V x'", true, false, true),
            (encoders, "exit 1", true, false, false),
            ("echo ' V....D libx265  HEVC'", filters, false, true, true),
        ] {
            let body = format!(
                "[ \"$1\" = -hide_banner ] || exit 9\n\
                 case \"$2\" in -encoders) {encoders} ;; -filters) {filters} ;; esac"
            );
            let program = fake(&dir, &body).await;
            let asked = ask(&program, limit).await.unwrap();
            assert_eq!(asked.program, program);
            assert_eq!(
                (asked.h264, asked.tone_map, asked.filters_listed),
                (h264, tone_map, filters_listed)
            );
        }
        let program = fake(&dir, "exit 1").await;
        assert!(ask(&program, limit).await.is_none());
        assert!(ask(&dir.0.join("none"), limit).await.is_none());
    }

    /// Were its time to run on while the app is stopped (Ctrl-Z), it would count as one
    /// without H.264, and the video would go out unconverted.
    #[tokio::test]
    async fn ffmpeg_asked_as_the_app_stops_answers_when_it_is_back() {
        static OWN: Holds = Holds::new();
        let dir = Scratch::new("ffmpeg-asked-hold");
        let (pid, go) = (dir.0.join("pid"), dir.0.join("go"));
        let body = format!(
            "{}\n{}\necho ' V....D libx264  H.264'",
            notes_its_number(&pid),
            waits_for(&go)
        );
        let program = fake(&dir, &body).await;
        let time = Duration::from_secs(4);
        let (asked, ()) = tokio::join!(
            ask(&program, || OWN.limit(time)),
            stop_for_longer_than(time, &OWN, &pid, &go)
        );
        assert!(asked.unwrap().h264);
    }
}
