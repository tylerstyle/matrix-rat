//! A file from the server for the browser's downloads or its player goes through the app's
//! memory in pieces ([`pass`]), which wait outside of it ([`Outside`], a `Blob` each) until
//! all came. That memory never shrinks: a file that lay in it whole would keep its size
//! until the page was closed.
//!
//! The pieces of an encrypted file are decrypted as they come, and its check sum is over
//! all of it, so it is known at the end only. Until then nothing of it leaves [`pass`]:
//! no address, no `Blob`, no byte. What waits outside is put together only against
//! [`Fits`], which only the check gives; given up before that, on an error, a cancel or a
//! time-out, the pieces are dropped with the future.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use matrix_sdk::SendOutsideWasm;
use matrix_sdk::encryption::MediaEncryptionInfo;
#[cfg(not(target_family = "wasm"))]
use tokio::task::yield_now as yield_turn;

use super::{DECRYPT_CHUNK, InPlace, InPlaceRead, Progress, Refused, stalled};
use crate::files::OutsideFile;
use crate::rt;
#[cfg(target_family = "wasm")]
use crate::rt::yield_turn;
use crate::time::Instant;

/// The most of a file that is in the app's memory: one piece, as it is decrypted and as it
/// is kept outside.
pub(super) const PIECE: usize = DECRYPT_CHUNK;

/// Where the parts of a file come from: the server's answer.
pub(super) trait Incoming: SendOutsideWasm {
    type Part: Part;

    /// The next part, of whatever size, `None` after the last one; refused if it does not
    /// come by `deadline`.
    fn next(
        &mut self,
        deadline: Instant,
    ) -> impl Future<Output = Result<Option<Self::Part>, Refused>> + SendOutsideWasm;
}

/// A part of a file as it came, in the browser outside the app's memory: some give 20 MB
/// and more at once.
pub(super) trait Part: SendOutsideWasm {
    fn size(&self) -> usize;
    /// Fills `into` with what is at `from`.
    fn copy(&self, from: usize, into: &mut [u8]);
}

/// Where the pieces wait until all came, outside the app's memory; dropped, they are gone.
pub(super) trait Outside: SendOutsideWasm {
    fn keep(&mut self, piece: &[u8]) -> Result<(), Refused>;
    /// The file they are together. It has no type: whoever takes it gives it one.
    fn whole(&mut self, fits: Fits) -> Result<OutsideFile, Refused>;
    fn size(&self, file: &OutsideFile) -> u64;
    /// Whether the byte at `at` can be read.
    fn reads(&self, file: &OutsideFile, at: u64) -> impl Future<Output = bool> + SendOutsideWasm;
}

/// The word that a file may be put together: all of it came, and the check sum of an
/// encrypted one fitted. Only [`Check::end`] gives it.
pub(super) struct Fits(());

/// What the pieces of a file go through on their way: the decryptor, if it is encrypted.
struct Check<'a>(Option<InPlace<'a>>);

impl Check<'_> {
    fn piece(&mut self, piece: &mut [u8]) -> Result<(), Refused> {
        match &mut self.0 {
            Some(decryptor) => decryptor.decrypt(piece),
            None => Ok(()),
        }
    }

    fn end(self) -> Result<Fits, Refused> {
        if let Some(mut decryptor) = self.0 {
            decryptor.check()?;
        }
        Ok(Fits(()))
    }
}

/// A file that came whole and, if it was encrypted, whose check sum fitted. Only [`pass`]
/// makes one.
pub(crate) struct Checked {
    file: OutsideFile,
    size: u64,
    first: Vec<u8>,
}

impl Checked {
    pub(super) fn size(&self) -> u64 {
        self.size
    }

    /// Its first bytes, as many as [`pass`] was asked to keep.
    pub(super) fn first(&self) -> &[u8] {
        &self.first
    }

    /// The file, its size and its first bytes.
    pub(crate) fn into_parts(self) -> (OutsideFile, u64, Vec<u8>) {
        (self.file, self.size, self.first)
    }

    /// A file of these bytes, for the tests of what comes after.
    #[cfg(test)]
    pub(crate) fn of(bytes: &[u8]) -> Self {
        Self {
            file: bytes.into(),
            size: bytes.len() as u64,
            first: bytes[..bytes.len().min(PIECE)].to_vec(),
        }
    }

    /// One that begins with these bytes and calls itself `size` bytes large, for the
    /// tests of the limits: nobody has to hold 250 MB for them.
    #[cfg(test)]
    pub(crate) fn of_size(bytes: &[u8], size: u64) -> Self {
        Self {
            size,
            ..Self::of(bytes)
        }
    }
}

/// Takes the file that comes from `incoming` to `outside` piece by piece, never more than
/// [`PIECE`] of it in the app's memory, decrypted with `key` if it is encrypted. Refused
/// when more than `limit` bytes come (counted here, whatever the server says), when it made
/// no progress for `idle`, when the check sum does not fit, or when the browser could not
/// keep all of it. Its first bytes, at most `first` and [`PIECE`], stay at hand for what
/// goes by them.
pub(super) async fn pass<I: Incoming, O: Outside>(
    mut incoming: I,
    mut outside: O,
    key: Option<MediaEncryptionInfo>,
    limit: u64,
    idle: Duration,
    first: usize,
) -> Result<Checked, Refused> {
    let mut source = InPlaceRead {
        eof: Arc::new(AtomicBool::new(false)),
    };
    let mut check = Check(match key {
        Some(key) => Some(InPlace::new(&mut source, key)?),
        None => None,
    });
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(PIECE).is_err() {
        tracing::debug!("could not allocate media buffer");
        return Err(Refused::Failed);
    }
    buffer.resize(PIECE, 0);
    let mut filled = 0;
    let mut size: u64 = 0;
    let mut head: Option<Vec<u8>> = None;
    let mut hand_over = |piece: &mut [u8], outside: &mut O| {
        check.piece(piece)?;
        head.get_or_insert_with(|| piece[..piece.len().min(first)].to_vec());
        outside.keep(piece)
    };

    let mut progress = Progress::new(idle);
    while let Some(part) = incoming.next(progress.deadline()).await? {
        let came = Instant::now();
        let length = part.size();
        progress.came(length, came);
        size = size.saturating_add(length as u64);
        if size > limit {
            return Err(Refused::TooLarge(None));
        }
        let mut at = 0;
        while at < length {
            let n = (length - at).min(PIECE - filled);
            part.copy(at, &mut buffer[filled..filled + n]);
            at += n;
            filled += n;
            if filled == PIECE {
                hand_over(&mut buffer, &mut outside)?;
                filled = 0;
                // The page's thread is this one: a tap on Close has its turn.
                yield_turn().await;
            }
        }
        progress.held(Instant::now().saturating_duration_since(came));
    }
    if filled > 0 {
        hand_over(&mut buffer[..filled], &mut outside)?;
    }
    drop(buffer);

    let fits = check.end()?;
    let file = outside.whole(fits)?;
    if outside.size(&file) != size {
        tracing::debug!("the browser did not keep all of a download");
        return Err(Refused::Failed);
    }
    // Chromium takes a `Blob` it has no room for without a word, says its size, and fails
    // when it is read. An empty one has nothing to read.
    if let Some(last) = size.checked_sub(1)
        && !rt::timeout(idle, outside.reads(&file, last))
            .await
            .map_err(|_| stalled())?
    {
        tracing::debug!("the browser could not keep a download");
        return Err(Refused::Failed);
    }
    Ok(Checked {
        file,
        size,
        first: head.unwrap_or_default(),
    })
}

#[cfg(target_family = "wasm")]
pub(super) use browser::{Answered, Blobs};
#[cfg(not(target_family = "wasm"))]
pub(super) use native::Memory;

/// The browser's answer, and its `Blob`s.
#[cfg(target_family = "wasm")]
mod browser {
    use js_sys::{Array, Uint8Array};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::Blob;

    use super::super::{Answer, Body, whole_body};
    use super::{Fits, Incoming, Instant, Outside, PIECE, Part, Refused};

    /// The body of an [`Answer`]. Dropped before its end, it tells the browser that the
    /// rest is not wanted, and the transfer is aborted (with the answer).
    pub(in super::super) struct Answered {
        answer: Answer,
        body: Body,
        ended: bool,
    }

    impl Answered {
        pub(in super::super) fn new(answer: Answer) -> Self {
            Self {
                body: Body::of(&answer.response),
                answer,
                ended: false,
            }
        }
    }

    impl Drop for Answered {
        fn drop(&mut self) {
            if !self.ended
                && let Body::Stream(stream) = &self.body
            {
                stream.cancel();
            }
        }
    }

    impl Incoming for Answered {
        type Part = Uint8Array;

        async fn next(&mut self, deadline: Instant) -> Result<Option<Uint8Array>, Refused> {
            let part = match &self.body {
                Body::Empty => None,
                Body::Stream(stream) => stream.next(deadline).await?,
                Body::Whole => {
                    let whole = whole_body(&self.answer.response, deadline).await?;
                    self.body = Body::Empty;
                    Some(whole)
                }
            };
            if part.is_none() {
                self.ended = true;
                self.answer.all_came();
            }
            Ok(part)
        }
    }

    impl Part for Uint8Array {
        fn size(&self) -> usize {
            self.byte_length() as usize
        }

        fn copy(&self, from: usize, into: &mut [u8]) {
            // Within the part's size, which is a `u32`.
            self.subarray(from as u32, (from + into.len()) as u32)
                .copy_to(into);
        }
    }

    /// Each piece in a `Blob` of its own, all of them without a type.
    pub(in super::super) struct Blobs {
        /// The way out of the app's memory, used for every piece: a `Blob` takes a copy.
        /// This download's own, gone with it.
        scratch: Uint8Array,
        pieces: Array,
    }

    impl Blobs {
        pub(in super::super) fn new() -> Self {
            Self {
                scratch: Uint8Array::new_with_length(PIECE as u32),
                pieces: Array::new(),
            }
        }
    }

    impl Outside for Blobs {
        fn keep(&mut self, piece: &[u8]) -> Result<(), Refused> {
            // The piece alone: behind a short one lies the end of the one before.
            let part = self.scratch.subarray(0, piece.len() as u32);
            part.copy_from(piece);
            let blob = Blob::new_with_u8_array_sequence(&Array::of1(&part))
                .ok()
                .filter(|blob| blob.size() == piece.len() as f64)
                .ok_or_else(|| {
                    tracing::debug!("the browser could not keep a piece of a download");
                    Refused::Failed
                })?;
            self.pieces.push(&blob);
            Ok(())
        }

        fn whole(&mut self, _fits: Fits) -> Result<Blob, Refused> {
            Blob::new_with_blob_sequence(&self.pieces).map_err(|_| {
                tracing::debug!("the browser could not put a download together");
                Refused::Failed
            })
        }

        fn size(&self, file: &Blob) -> u64 {
            file.size() as u64
        }

        async fn reads(&self, file: &Blob, at: u64) -> bool {
            let Ok(byte) = file.slice_with_f64_and_f64(at as f64, (at + 1) as f64) else {
                return false;
            };
            JsFuture::from(byte.array_buffer())
                .await
                .is_ok_and(|read| Uint8Array::new(&read).byte_length() == 1)
        }
    }
}

/// What stands in for them natively, where only tests download as the browser does.
#[cfg(not(target_family = "wasm"))]
mod native {
    use matrix_sdk::bytes::Bytes;
    use matrix_sdk::reqwest::Response;

    use super::super::download_failed;
    use super::{Fits, Incoming, Instant, Outside, OutsideFile, Part, Refused, rt, stalled};

    impl Incoming for Response {
        type Part = Bytes;

        async fn next(&mut self, deadline: Instant) -> Result<Option<Bytes>, Refused> {
            rt::timeout_at(deadline, self.chunk())
                .await
                .map_err(|_| stalled())?
                .map_err(download_failed)
        }
    }

    impl Part for Bytes {
        fn size(&self) -> usize {
            self.len()
        }

        fn copy(&self, from: usize, into: &mut [u8]) {
            into.copy_from_slice(&self[from..from + into.len()]);
        }
    }

    #[derive(Default)]
    pub(in super::super) struct Memory(Vec<u8>);

    impl Outside for Memory {
        fn keep(&mut self, piece: &[u8]) -> Result<(), Refused> {
            self.0.extend_from_slice(piece);
            Ok(())
        }

        fn whole(&mut self, _fits: Fits) -> Result<OutsideFile, Refused> {
            Ok(std::mem::take(&mut self.0).into())
        }

        fn size(&self, file: &OutsideFile) -> u64 {
            file.len() as u64
        }

        async fn reads(&self, file: &OutsideFile, at: u64) -> bool {
            usize::try_from(at).is_ok_and(|at| file.get(at).is_some())
        }
    }
}

#[cfg(test)]
mod tests;
