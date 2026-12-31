//! A file saved into a folder: what comes from the server is written piece by piece on a thread of
//! its own, to a name that says it is not complete, and gets its own name once all of it is there
//! and checked. A save that is given up leaves nothing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::reqwest;
use matrix_sdk::ruma::events::room::MediaSource;

use crate::files::{self, Saved};
use crate::matrix::media::decrypt::decrypt_to_writer;
use crate::matrix::media::http::{Progress, Refused, download_failed, open_get, stalled};
use crate::matrix::media::source::{Wanted, address, at_either_address, from_store};
use crate::rt;

/// Pieces of a download on their way to the thread that writes them.
enum Piece {
    Bytes(matrix_sdk::bytes::Bytes),
    /// All came: without it the download ended early, and nothing is kept.
    End,
}

/// Downloads `source` into `dir` under its `name` (or a free name like it), decrypting
/// it if needed, piece by piece: never more than `limit` bytes, given up after `idle`
/// without [`Progress`]. The file appears under its name only when it is complete (and,
/// if it was encrypted, its hash checked); one given up leaves nothing behind. An unencrypted
/// file in the SDK's media store, a local send-queue echo, or a verified encrypted entry
/// (keyed by address, ciphertext hash, key, and IV) is taken from there; otherwise the
/// remote file is streamed, decrypted, and hash-checked. One that comes empty is a failed
/// download if it has `declared` bytes, and else said to be so ([`Saved::Empty`]).
pub(in crate::matrix::media) async fn save_to_dir(
    client: &Client,
    source: &MediaSource,
    dir: PathBuf,
    name: String,
    declared: Option<u64>,
    limit: u64,
    idle: Duration,
) -> Result<Saved, String> {
    const FAILED_DOWNLOAD: &str = "the download failed";
    const FAILED_WRITE: &str = "writing the file failed";
    let clean = files::safe_name(&name);
    let too_large = |size: Option<u64>| files::too_large_to_save(&clean, size, limit);
    let refused = |refused: Refused| match refused {
        Refused::TooLarge(size) | Refused::LargerThanDeclared { actual: size, .. } => {
            too_large(size)
        }
        Refused::Busy | Refused::Failed => FAILED_DOWNLOAD.to_owned(),
    };
    let (kept, _) = from_store(client, source, None, limit)
        .await
        .map_err(refused)?;
    let at = |path, size: u64| {
        if size == 0 {
            Saved::Empty(path)
        } else {
            Saved::Path(path)
        }
    };
    if let Some(bytes) = kept {
        let size = bytes.len() as u64;
        return tokio::task::spawn_blocking(move || files::write_new(&dir, &name, &bytes))
            .await
            .map_err(|_| FAILED_WRITE.to_owned())?
            .map(|path| at(path, size))
            .map_err(|err| format!("{err}"));
    }
    let open = |url, authenticated| open_get(client, url, authenticated, limit, idle);
    let response = at_either_address(client, address(source), None, open)
        .await
        .map_err(refused)?;
    let info = match source {
        MediaSource::Plain(_) => None,
        MediaSource::Encrypted(file) => Some(MediaEncryptionInfo::from((**file).clone())),
    };
    // A few pieces may wait for the disk; then the download waits for it.
    let (pieces, received) = tokio::sync::mpsc::channel(4);
    // Set if this save is given up (its task dropped: the session ended, or its time ran
    // out) while the writer still works: it then keeps nothing, where it could otherwise
    // name the file after the user was told the save failed.
    let given_up = GivenUp::default();
    let writer = {
        let given_up = given_up.flag();
        tokio::task::spawn_blocking(move || {
            write_pieces(Pieces::new(received), info, &dir, &name, limit, &given_up)
        })
    };
    let whole = |size| Wanted::File(declared).came(source, size);
    let streamed = stream_pieces(response, limit, idle, &pieces, whole).await;
    if streamed.is_ok() {
        let _ = pieces.send(Piece::End).await;
    }
    // Without `End` the writer drops what it wrote.
    drop(pieces);
    let written = writer.await.map_err(|_| FAILED_WRITE.to_owned());
    given_up.disarm();
    let written = written?;
    let size = streamed.map_err(refused)?;
    written.map(|path| at(path, size))
}

/// Tells the writer of a save that it was given up, when dropped before [`Self::disarm`].
#[derive(Default)]
struct GivenUp {
    flag: Arc<std::sync::atomic::AtomicBool>,
    done: bool,
}

impl GivenUp {
    pub(in crate::matrix::media) fn flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.flag.clone()
    }

    pub(in crate::matrix::media) fn disarm(mut self) {
        self.done = true;
    }
}

impl Drop for GivenUp {
    fn drop(&mut self) {
        if !self.done {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Sends the body of `response` to the writer piece by piece, and says how many bytes it had:
/// given up when it passes `limit`, when it made no progress for `idle`, when `whole` refuses
/// what came to its end, or when the writer stopped.
async fn stream_pieces(
    mut response: reqwest::Response,
    limit: u64,
    idle: Duration,
    pieces: &tokio::sync::mpsc::Sender<Piece>,
    whole: impl Fn(u64) -> Result<(), Refused>,
) -> Result<u64, Refused> {
    let mut length: u64 = 0;
    let mut progress = Progress::new(idle);
    loop {
        let next = tokio::select! {
            // The writer ended (it could not write: a folder it may not write in, a full
            // disk): it says why, at once, not when the next piece comes.
            () = pieces.closed() => return Ok(length),
            next = rt::timeout_at(progress.deadline(), response.chunk()) => next,
        };
        let Some(chunk) = next.map_err(|_| stalled())?.map_err(download_failed)? else {
            return whole(length).map(|()| length);
        };
        let bytes = chunk.len();
        length = length.saturating_add(bytes as u64);
        if length > limit {
            return Err(Refused::TooLarge(None));
        }
        let handed = crate::time::Instant::now();
        if pieces.send(Piece::Bytes(chunk)).await.is_err() {
            return Ok(length);
        }
        let now = crate::time::Instant::now();
        progress.held(now.saturating_duration_since(handed));
        progress.came(bytes, now);
    }
}

/// The pieces of a download, read on the thread that writes them.
struct Pieces {
    received: tokio::sync::mpsc::Receiver<Piece>,
    current: matrix_sdk::bytes::Bytes,
    at: usize,
}

impl Pieces {
    pub(in crate::matrix::media) fn new(received: tokio::sync::mpsc::Receiver<Piece>) -> Self {
        Self {
            received,
            current: matrix_sdk::bytes::Bytes::new(),
            at: 0,
        }
    }
}

impl std::io::Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at >= self.current.len() {
            #[expect(
                clippy::disallowed_methods,
                reason = "a blocking thread of its own (`save_to_dir`), which waits for the download's next piece; the download ends it by dropping the sender"
            )]
            let next = self.received.blocking_recv();
            match next {
                Some(Piece::Bytes(bytes)) => {
                    self.current = bytes;
                    self.at = 0;
                }
                Some(Piece::End) => return Ok(0),
                None => return Err(std::io::Error::other("the download ended early")),
            }
        }
        let piece = self.current.get(self.at..).unwrap_or_default();
        let n = piece.len().min(buf.len());
        buf[..n].copy_from_slice(&piece[..n]);
        self.at += n;
        Ok(n)
    }
}

/// Writes what `pieces` brings into a new file in `dir`, decrypted with `info` if it is
/// encrypted, and gives it its name once all came, unless the save was `given_up`
/// meanwhile. Runs on a blocking thread.
fn write_pieces(
    mut pieces: Pieces,
    info: Option<MediaEncryptionInfo>,
    dir: &std::path::Path,
    name: &str,
    limit: u64,
    given_up: &std::sync::atomic::AtomicBool,
) -> Result<PathBuf, String> {
    let mut file = files::NewFile::create(dir, name).map_err(|err| format!("{err}"))?;
    copy_pieces(&mut pieces, info, &mut file, limit)?;
    // Dropped unfinished, here or on an error above: nothing of it stays. (A save given
    // up from here on is published all the same: too late to tell apart.)
    if given_up.load(std::sync::atomic::Ordering::Acquire) {
        return Err("the download was given up".to_owned());
    }
    file.finish().map_err(|err| format!("{err}"))
}

/// Copies what `pieces` brings into `out`, decrypted with `info` if it is encrypted. What
/// could not be written is told as such (a full disk, say), not as a failed download.
fn copy_pieces<W: std::io::Write>(
    pieces: &mut Pieces,
    info: Option<MediaEncryptionInfo>,
    out: &mut W,
    limit: u64,
) -> Result<(), String> {
    let mut out = TrackWrite { out, error: None };
    let copied = match info {
        // A download that ended early, a wrong hash or a file that could not be written.
        Some(info) => decrypt_to_writer(pieces, &mut out, info, limit).map(|_| ()),
        None => std::io::copy(pieces, &mut out).map(|_| ()).map_err(|err| {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not save a file");
            Refused::Failed
        }),
    };
    match (copied, out.error) {
        (Ok(()), _) => Ok(()),
        (Err(_), Some(error)) => Err(error),
        (Err(_), None) => Err("the download failed".to_owned()),
    }
}

/// A writer that keeps what went wrong with it, for the user: the decryptor and
/// `io::copy` only say that something did.
struct TrackWrite<'a, W> {
    out: &'a mut W,
    error: Option<String>,
}

impl<W: std::io::Write> std::io::Write for TrackWrite<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.out.write(buf).inspect_err(|err| {
            if err.kind() != std::io::ErrorKind::Interrupted {
                self.error = Some(format!("{err}"));
            }
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out
            .flush()
            .inspect_err(|err| self.error = Some(format!("{err}")))
    }
}

#[cfg(test)]
mod tests;
