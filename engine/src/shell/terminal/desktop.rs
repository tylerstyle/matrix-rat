//! What the app asks of the desktop around the terminal: opening a link or a file, putting text
//! on the clipboard, raising the window. Notifications are shown by `notify.rs` at the root of
//! the engine.

use std::io::{self, Write};
use std::sync::Arc;

use anyhow::Result;

use super::icon_cache;
use crate::app::OsRequest;

/// Puts text on the system clipboard through the terminal (OSC 52), which also works
/// over SSH. Terminals that do not support it ignore it.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    let mut out = io::stdout();
    // What is copied can be a secret (a recovery key): its encoded form is wiped too.
    let encoded = zeroize::Zeroizing::new(base64(text.as_bytes()));
    write!(out, "\x1b]52;c;{}\x1b\\", encoded.as_str())?;
    out.flush()?;
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Hands a link or a file to the desktop's program for it. Best effort; the login
/// form also shows the address to open by hand.
fn open_in_browser(url: &str) {
    let _ = open_with("xdg-open", url);
}

/// Starts `program` with `target` and waits for its end in the background: a program
/// that ended and was never waited for stays in the process table for as long as the
/// app runs, one for each link opened. It runs in a process group of its own, so that
/// the terminal's hang-up and keys do not reach what it opens (a browser it starts, for
/// one); and it is not killed with the app, as what it opened is the user's. Returns
/// its number, if it started.
pub(super) fn open_with(program: &str, target: &str) -> Option<u32> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = match tokio::process::Command::from(command).spawn() {
        Ok(child) => child,
        Err(err) => {
            // The kind only: not the program, nor what was to be opened.
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not open a link or a file");
            return None;
        }
    };
    let id = child.id();
    crate::rt::spawn(async move {
        let _ = child.wait().await;
    });
    id
}

/// Does what the app asked of the desktop. `notice_icons`: the icon files of desktop
/// notifications; `crash_note_file`: `<log_dir>/last-crash.txt` cleared on request.
/// Returns `Some(cleared)` when `OsRequest::ClearCrashNote` was handled so `App` can
/// confirm or report deletion failure.
pub(super) fn carry_out(
    requests: Vec<OsRequest>,
    notice_icons: &Arc<icon_cache::IconCache>,
    crash_note_file: &std::path::Path,
) -> Option<bool> {
    let mut cleared_crash_note = None;
    for request in requests {
        match request {
            OsRequest::Open(target) => open_in_browser(&target),
            OsRequest::RaiseWindow(command) => crate::focus::raise_window(&command),
            OsRequest::ClearNoticeIcons => {
                let _ = notice_icons.clear_in_background();
            }
            OsRequest::ClearCrashNote => {
                cleared_crash_note = Some(crate::crash::remove_note_file(crash_note_file).is_ok());
            }
            // Never asked here: the terminal takes paths, writes into its download
            // folder, and has no such permission.
            OsRequest::RequestNotificationPermission
            | OsRequest::PickFiles { .. }
            | OsRequest::Download { .. }
            | OsRequest::DownloadSecret { .. }
            | OsRequest::ReadClipboard { .. }
            | OsRequest::EstimateStorage { .. } => {}
            // The browser's: the terminal's app never asks for them.
            OsRequest::Navigate(_)
            | OsRequest::PushSubscribe { .. }
            | OsRequest::PushUnsubscribe { .. }
            | OsRequest::Reload
            | OsRequest::ApplyUpdate
            | OsRequest::DecodeImage { .. }
            | OsRequest::StoreAnimBlob { .. }
            | OsRequest::DownscaleAvatar { .. }
            | OsRequest::SampleBitmapRgba { .. }
            | OsRequest::ReleaseImages(_)
            | OsRequest::UnlockAudio { .. }
            | OsRequest::ReleaseAudio
            | OsRequest::PlayAudio { .. }
            | OsRequest::PlayVoicePreview { .. }
            | OsRequest::AudioControl { .. }
            | OsRequest::UnlockVideo
            | OsRequest::ReleaseVideo
            | OsRequest::PlayVideo { .. }
            | OsRequest::DownloadVideo { .. }
            | OsRequest::CloseVideo
            | OsRequest::StartRecording { .. }
            | OsRequest::RecordControl { .. } => {}
        }
    }
    cleared_crash_note
}

#[cfg(test)]
mod tests;
