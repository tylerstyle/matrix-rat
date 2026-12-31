//! Saving a file: into a folder, piece by piece as it comes and under its name only once it is
//! complete, or for the browser's own downloads.

#[cfg(not(target_family = "wasm"))]
mod folder;

use std::time::Duration;

use matrix_sdk::Client;

use super::budget::{BUSY_DOWNLOAD, ByteBudget, NotHad, whole_file};
use super::http::Refused;
use super::source::{Downloaded, get_outside};
use super::{IDLE, Media, pieces};
use crate::files::{self, SaveTo, Saved};
use crate::images::{human_size_down, human_size_up};
use crate::matrix::MatrixEvent;
use crate::model::Attachment;
#[cfg(not(target_family = "wasm"))]
use crate::rt;

#[cfg(not(target_family = "wasm"))]
pub(super) use folder::save_to_dir;

/// A save into a folder goes on as long as data comes ([`super::http::Progress`]), up to
/// [`files::SAVE_MAX`]: this is only a last bound, for a server that keeps sending
/// forever. A day: 4 GB in it takes no more than 0.4 Mbit/s.
#[cfg(not(target_family = "wasm"))]
pub(super) const SAVE_CEILING: Duration = Duration::from_secs(24 * 60 * 60);

/// A save through the browser's downloads (up to its limit) may take this long in all.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

impl Media {
    /// Downloads a file (decrypting it if needed) and either writes it into a folder
    /// under a name that is free there ([`SaveTo::Dir`]) or returns it for a browser
    /// download ([`SaveTo::Download`], [`get_outside`]). The outcome arrives as
    /// [`MatrixEvent::FileSaved`].
    pub fn save(&self, file: Attachment, to: SaveTo, open: bool, max_bytes: Option<u64>) {
        let client = self.client.clone();
        let save_slot = self.save_slot.clone();
        let inflight_budget = self.inflight_budget.clone();
        let key = file.key.clone();
        self.spawn_save_work(key, open, async move {
            let _slot = save_slot.acquire().await;
            match to {
                // Piece by piece, with a cap, given up when it stalls; it goes on as long
                // as data comes, up to a day.
                #[cfg(not(target_family = "wasm"))]
                SaveTo::Dir(dir) => {
                    let (source, size, most) = (&file.source, file.size, files::SAVE_MAX);
                    let work = save_to_dir(&client, source, dir, file.name, size, most, IDLE);
                    let saved = rt::timeout(SAVE_CEILING, work).await;
                    saved.unwrap_or_else(|_| Err("the download took too long".to_owned()))
                }
                // The browser saves through its own downloads (`SaveTo::Download`).
                #[cfg(target_family = "wasm")]
                SaveTo::Dir(_) => Err("the browser saves through its downloads".to_owned()),
                SaveTo::Download => {
                    let limit = max_bytes.unwrap_or(files::LARGE_FILE);
                    save_outside(&client, file, limit, inflight_budget.as_ref()).await
                }
            }
        });
    }

    /// Tells what came of a download, [`MatrixEvent::FileSaved`]; one at a time for a file.
    fn spawn_save_work<F>(&self, key: String, open: bool, work: F)
    where
        F: Future<Output = Result<Saved, String>> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let id = (format!("save {key}"), true);
        let event = move |result| MatrixEvent::FileSaved { key, open, result };
        let panicked = Err("the download failed".to_owned());
        self.once("media::save", id, event, panicked, work);
    }
}

/// Downloads `file`, of at most `limit` bytes, for the browser's own downloads.
async fn save_outside(
    client: &Client,
    file: Attachment,
    limit: u64,
    budget: Option<&ByteBudget>,
) -> Result<Saved, String> {
    // Its type goes by its beginning: a photo's header may lie far into it.
    let (source, size, first) = (&file.source, file.size, pieces::PIECE);
    let download = |limit| get_outside(client, source, size, limit, IDLE, first);
    let got = whole_file(budget, file.size, limit, false, SAVE_TIMEOUT, download).await;
    let downloaded = got.map_err(|not| not_saved(&files::safe_name(&file.name), limit, not))?;
    let hint = file.audio.as_ref().and_then(|audio| audio.mime.as_deref());
    let hint = hint.or(file.mime.as_deref());
    to_download(&file.name, hint, downloaded, limit)
}

/// Why the browser did not get the file `clean` (its name), of which it takes `limit` bytes.
fn not_saved(clean: &str, limit: u64, not: NotHad) -> String {
    let too_large = || {
        let most = human_size_down(limit);
        format!("{clean} is too large: the browser takes up to {most}")
    };
    match not {
        NotHad::TookTooLong => "the download took too long".to_owned(),
        NotHad::Refused(refused) => match refused {
            Refused::LargerThanDeclared {
                actual: Some(size), ..
            } => format!(
                "{clean} is larger than its sender declared ({})",
                human_size_up(size)
            ),
            Refused::LargerThanDeclared { actual: None, .. } => {
                format!("{clean} is larger than its sender declared")
            }
            Refused::TooLarge(Some(size)) => {
                crate::upload::too_large_for_limit(clean, size, limit).unwrap_or_else(too_large)
            }
            Refused::TooLarge(None) => too_large(),
            Refused::Busy => format!("{clean}: {BUSY_DOWNLOAD} to finish"),
            Refused::Failed => "the download failed".to_owned(),
        },
    }
}

/// Checks a download against `limit`, cleans the sender's file name, and chooses a safe
/// content type for [`Saved::Bytes`], by the name and the first bytes.
fn to_download(
    name: &str,
    hint: Option<&str>,
    downloaded: Downloaded,
    limit: u64,
) -> Result<Saved, String> {
    let clean = files::safe_name(name);
    if let Some(reason) = crate::upload::too_large_for_limit(&clean, downloaded.size(), limit) {
        return Err(reason);
    }
    let mime = crate::upload::download_mime(&clean, downloaded.first(), hint);
    Ok(Saved::Bytes {
        name: clean,
        mime,
        data: downloaded.into(),
    })
}

#[cfg(test)]
mod tests;
