//! Decrypting a file of an encrypted message, in place and in slices, or from a reader into a
//! writer. Its check sum is compared at the end: before that, nothing may be done with it.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk_base::crypto::AttachmentDecryptor;

use super::http::Refused;
#[cfg(target_family = "wasm")]
use crate::rt;

/// Plaintext chunk size processed between browser event-loop yields when decrypting
/// encrypted media on the single-threaded wasm runtime (~10–15 ms per slice so Close,
/// Esc, and `CancelVideo` stay responsive on 100–250 MB videos).
pub(super) const DECRYPT_CHUNK: usize = 512 * 1024;

/// Reader for in-place decryption with [`AttachmentDecryptor`]: each non-empty slice
/// passed to `read` already contains the next ciphertext chunk, so returning
/// `Ok(buf.len())` lets `AttachmentDecryptor` hash the ciphertext and apply the
/// AES-256-CTR keystream directly in place (zero second full-file allocation). Flipping
/// `eof` to `true` makes the final probe return `Ok(0)` so `AttachmentDecryptor` verifies
/// the SHA-256 digest before any plaintext is handed back to the caller.
#[derive(Default)]
pub(super) struct InPlaceRead {
    eof: Arc<AtomicBool>,
}

impl Read for InPlaceRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.eof.load(Ordering::Relaxed) {
            Ok(0)
        } else {
            Ok(buf.len())
        }
    }
}

/// Decrypts an attachment where it lies, one piece after another ([`Self::decrypt`]), and
/// checks the SHA-256 digest of all of them at the end ([`Self::check`]). A piece is
/// plaintext before that: whoever has it keeps it to themselves until the check fitted.
pub(super) struct InPlace<'a> {
    reader: AttachmentDecryptor<'a, InPlaceRead>,
    eof: Arc<AtomicBool>,
}

impl<'a> InPlace<'a> {
    pub(super) fn new(
        source: &'a mut InPlaceRead,
        info: MediaEncryptionInfo,
    ) -> Result<Self, Refused> {
        let eof = Arc::clone(&source.eof);
        match AttachmentDecryptor::new(source, info) {
            Ok(reader) => Ok(Self { reader, eof }),
            Err(_) => {
                tracing::debug!("could not decrypt media");
                Err(Refused::Failed)
            }
        }
    }

    /// Decrypts the next piece. (An empty one never reaches the reader, which would take
    /// it for the end.)
    pub(super) fn decrypt(&mut self, piece: &mut [u8]) -> Result<(), Refused> {
        let mut done = 0;
        while done < piece.len() {
            match self.reader.read(&mut piece[done..]) {
                Ok(0) => {
                    tracing::debug!("unexpected EOF while decrypting media");
                    return Err(Refused::Failed);
                }
                Ok(n) => done += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    tracing::debug!("could not decrypt media");
                    return Err(Refused::Failed);
                }
            }
        }
        Ok(())
    }

    /// Asks the reader for more once all pieces went through it: at the end
    /// `AttachmentDecryptor` checks the digest, and answers with an error if it does not
    /// fit.
    pub(super) fn check(&mut self) -> Result<(), Refused> {
        self.eof.store(true, Ordering::Relaxed);
        let mut probe = [0u8; 1];
        loop {
            match self.reader.read(&mut probe) {
                Ok(0) => return Ok(()),
                Ok(_) => {
                    tracing::debug!("decrypted media exceeded ciphertext length");
                    return Err(Refused::Failed);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    tracing::debug!("could not decrypt media");
                    return Err(Refused::Failed);
                }
            }
        }
    }
}

/// Chunked in-place AES-256-CTR attachment decryptor shared across native
/// (`spawn_blocking`) and `wasm32` (yielding between slices) so peak memory stays at
/// `1× file` and SHA-256 verification always completes before plaintext is returned.
struct DecryptState<'a> {
    decryptor: InPlace<'a>,
    data: Vec<u8>,
    written: usize,
}

impl<'a> DecryptState<'a> {
    fn new(
        source: &'a mut InPlaceRead,
        ciphertext: Vec<u8>,
        info: MediaEncryptionInfo,
    ) -> Result<Self, Refused> {
        Ok(Self {
            decryptor: InPlace::new(source, info)?,
            data: ciphertext,
            written: 0,
        })
    }

    /// Decrypts the next [`DECRYPT_CHUNK`] slice in place; returns `Ok(true)` if more
    /// chunks remain, or `Ok(false)` once EOF has been probed and SHA-256 verified.
    fn step(&mut self) -> Result<bool, Refused> {
        let total = self.data.len();
        if self.written < total {
            let end = self.written.saturating_add(DECRYPT_CHUNK).min(total);
            self.decryptor.decrypt(&mut self.data[self.written..end])?;
            self.written = end;
            if self.written < total {
                return Ok(true);
            }
        }
        // Before `finish` ever returns the decrypted bytes.
        self.decryptor.check()?;
        Ok(false)
    }

    fn finish(self) -> Vec<u8> {
        self.data
    }
}

/// Streams and decrypts an AES-256-CTR Matrix attachment from `input` into `output` in
/// bounded 64 KiB chunks, enforcing `max_bytes` and verifying the SHA-256 digest at EOF.
///
/// Callers writing to disk must write to a temporary file and rename it into place only
/// after `Ok(written)` returns, because AES-CTR emits bytes before the final SHA-256
/// digest check runs at EOF.
#[cfg(not(target_family = "wasm"))]
pub(super) fn decrypt_to_writer<R: Read, W: std::io::Write>(
    input: &mut R,
    output: &mut W,
    info: MediaEncryptionInfo,
    max_bytes: u64,
) -> Result<u64, Refused> {
    let mut reader = AttachmentDecryptor::new(input, info).map_err(|_| {
        tracing::debug!("could not decrypt media");
        Refused::Failed
    })?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                if total.saturating_add(n as u64) > max_bytes {
                    return Err(Refused::TooLarge(None));
                }
                if output.write_all(&buf[..n]).is_err() {
                    tracing::debug!("could not write decrypted media");
                    return Err(Refused::Failed);
                }
                total += n as u64;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                tracing::debug!("could not decrypt media");
                return Err(Refused::Failed);
            }
        }
    }
}

/// Decrypts an AES-256-CTR Matrix attachment in place on a blocking pool thread on native
/// targets so large attachments never pin a Tokio async worker thread or double RAM.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn decrypt_media(
    ciphertext: Vec<u8>,
    info: MediaEncryptionInfo,
) -> Result<Vec<u8>, Refused> {
    tokio::task::spawn_blocking(move || {
        let mut source = InPlaceRead::default();
        let mut state = DecryptState::new(&mut source, ciphertext, info)?;
        while state.step()? {}
        Ok(state.finish())
    })
    .await
    .unwrap_or(Err(Refused::Failed))
}

/// Decrypts an AES-256-CTR Matrix attachment in place in [`DECRYPT_CHUNK`] slices,
/// verifying its SHA-256 digest at EOF. On `wasm32` this yields to the browser event loop
/// between slices so Close/Esc and `CancelVideo` stay responsive and can abort mid-file
/// without allocating a second full-file buffer.
#[cfg(target_family = "wasm")]
pub(super) async fn decrypt_media(
    ciphertext: Vec<u8>,
    info: MediaEncryptionInfo,
) -> Result<Vec<u8>, Refused> {
    let mut source = InPlaceRead::default();
    let mut state = DecryptState::new(&mut source, ciphertext, info)?;
    while state.step()? {
        rt::yield_turn().await;
    }
    Ok(state.finish())
}

#[cfg(test)]
mod tests;
