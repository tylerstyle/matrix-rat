//! Pictures that move (GIF, animated WebP, APNG): the frames of a file, made into what a
//! terminal with kitty's graphics protocol is sent, once, to play them by itself.
//!
//! The file is a stranger's. Nothing its header says is believed: frames are decoded one
//! after the other, and what is counted is what came out (`Caps`). A picture whose frames
//! take too much memory at the size they are shown gets smaller ones, which the terminal
//! scales up; one that is still over the limits stays still, and says that it could move
//! (see `ui::image`).

use std::collections::VecDeque;

use super::Graphics;
use super::is_animated_png;
use super::store::Encoded;
use crate::model::{ImageInfo, MediaRef};

/// The most memory the frames of all pictures together may take in the terminal, playing
/// or not: four bytes for each pixel of each frame, at the size they are shown.
pub const MAX_BYTES_ALL: usize = 96 * 1024 * 1024;

/// What the frames are to be made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    /// The id the terminal will know the picture by.
    pub id: u32,
    /// The size it is shown at, in cells.
    pub size: (u16, u16),
    pub graphics: Graphics,
}

/// Why a picture does not play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It has one frame.
    Still,
    /// Too many frames, too large, or too slow to prepare.
    TooMuch,
    /// The pictures that play already take the memory it needs.
    NoRoom,
    /// The file could not be loaded or read.
    Failed,
}

/// A picture's frames, ready to be sent.
pub struct Animation {
    /// The first frame: a picture like any other, sent inside the cell it is drawn into.
    pub(super) first: Encoded,
    /// How long the first frame is shown, in milliseconds.
    pub(super) gap: u32,
    /// The later frames, each as the escape sequences that add it to the first.
    pub(super) frames: VecDeque<Vec<u8>>,
    /// What all frames take in the terminal.
    pub(super) bytes: usize,
}

#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
impl Animation {
    pub fn frame_count(&self) -> usize {
        self.frames.len() + 1
    }

    /// What all frames take in the terminal.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// What the first cell it is drawn into holds: the first frame, and a character that
    /// stands for a part of it.
    pub fn first_cell(&self) -> String {
        use ratatui::widgets::Widget;
        use ratatui_image::sliced::{SignedPosition, SlicedImage};
        let area = ratatui::layout::Rect::new(0, 0, self.first.size.0, self.first.size.1);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let position = SignedPosition { x: 0, y: 0 };
        SlicedImage::new(&self.first.protocol, position).render(area, &mut buffer);
        let cell = buffer.cell((0, 0));
        cell.map(|cell| cell.symbol().to_owned())
            .unwrap_or_default()
    }

    /// The escape sequences of the later frames.
    pub fn later_frames(&self) -> impl Iterator<Item = &[u8]> {
        self.frames.iter().map(Vec::as_slice)
    }
}

/// Numbers only: a picture is what somebody sent.
impl std::fmt::Debug for Animation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Animation")
            .field("frames", &(self.frames.len() + 1))
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

/// A picture whose frames the worker should fetch and prepare.
pub struct AnimationRequest {
    pub key: String,
    pub media: Box<MediaRef>,
    /// File size as stated by the sender.
    pub size: Option<u64>,
    /// For the full-window viewer, not between the messages.
    pub viewer: bool,
    pub job: Job,
}

/// A thumbnailed inline picture whose full file the browser worker should fetch once so
/// the page can animate it.
pub struct BrowserAnimRequest {
    pub key: String,
    pub media: Box<MediaRef>,
    /// File size as stated by the sender.
    pub size: Option<u64>,
    /// Hard byte cap for this browser animation (`10 MiB` desktop / `4 MiB` touch).
    pub max_bytes: u64,
}

/// Outcome payload of a browser full-file animated picture fetch.
pub struct BrowserAnim {
    /// Compressed bytes (empty when `moves == false` so still files are dropped in the worker).
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub moves: bool,
}

impl std::fmt::Debug for BrowserAnim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserAnim")
            .field("bytes_len", &self.bytes.len())
            .field("mime", &self.mime)
            .field("moves", &self.moves)
            .finish()
    }
}

/// Why a browser full-file animated picture fetch did not yield playable bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserAnimError {
    TooLarge,
    /// Invalid or unreadable image header: final for the session.
    Invalid,
    /// Timeout, busy budget, or network failure: retried after `RETRY` (or immediately on
    /// explicit click in `Click` mode).
    Transient,
}

/// What a message says about its picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stated {
    Still,
    /// Of a kind that often moves, and it does not say.
    Unknown,
    Moves,
}

impl Stated {
    pub fn of(info: &ImageInfo) -> Self {
        let mime = info.mime.as_deref().unwrap_or_default();
        let is = |kind: &str| mime.eq_ignore_ascii_case(kind);
        match info.animated {
            Some(false) => Self::Still,
            _ if is("image/gif") || is("image/apng") => Self::Moves,
            Some(true) if is("image/webp") || is("image/png") => Self::Moves,
            None if is("image/webp") => Self::Unknown,
            // A PNG that moves is rare: it is found out from the file, where that was
            // fetched for the still picture (a sticker, a small file).
            _ => Self::Still,
        }
    }
}

/// Whether a file is of a kind that can have more than one frame, from its first bytes.
/// Any GIF is: how many frames it has is only known at its end.
pub(crate) fn may_move(file: &[u8]) -> bool {
    file.starts_with(b"GIF8") || is_animated_webp(file) || is_animated_png(file)
}

/// Whether the extended header of a WebP file has the animation flag.
fn is_animated_webp(file: &[u8]) -> bool {
    file.starts_with(b"RIFF")
        && file.get(8..16) == Some(b"WEBPVP8X")
        && file.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

#[cfg(not(target_family = "wasm"))]
pub use native::prepare;
#[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
pub(crate) use native::{Caps, prepare_within};

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::io::{Cursor, Write};
    use std::time::Duration;

    use base64::Engine;
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    use image::{
        AnimationDecoder, Delay, DynamicImage, Frames, ImageDecoder, ImageFormat, Limits, RgbaImage,
    };

    use super::*;
    use crate::images::Protocol;
    use crate::images::store::{COMPRESS_ABOVE, encode_fitted, fit_to_pixels, pixels_of_cells};
    use crate::time::Instant;

    /// The most frames one picture may have.
    const MAX_FRAMES: usize = 300;
    /// The most memory its frames may take in the terminal (see [`MAX_BYTES_ALL`]). Those
    /// of a picture that would take more are made smaller, down to half its size (see
    /// [`smaller`]).
    const MAX_BYTES: usize = 32 * 1024 * 1024;
    /// The most pixels of the picture itself (its canvas): each frame is composed at that size
    /// before it is scaled down, however small the part of it that changes.
    const MAX_CANVAS: u64 = 3840 * 2160;
    /// What the decoder may allocate for each pixel of the canvas: its four bytes a few
    /// times over.
    const ALLOC_PER_PIXEL: u64 = 4 * 4;
    /// How long the frames of one file may take to prepare, all in all: also where they are
    /// made a second time, smaller. Looked at between frames.
    const MAX_TIME: Duration = Duration::from_secs(10);
    /// A frame shown for less than this many milliseconds is meant to be shown for
    /// [`USUAL_GAP`], as browsers take it: files that say 0 or 10 were made for programs that
    /// could not go faster.
    const SHORTEST_GAP: u128 = 20;
    const USUAL_GAP: u32 = 100;
    /// Base64 characters in one escape sequence, as the protocol limits them.
    const CHUNK: usize = 4096;

    /// The limits of one picture.
    #[derive(Clone, Copy)]
    pub struct Caps {
        pub frames: usize,
        pub bytes: usize,
        pub canvas: u64,
        pub time: Duration,
    }

    impl Caps {
        pub const USUAL: Self = Self {
            frames: MAX_FRAMES,
            bytes: MAX_BYTES,
            canvas: MAX_CANVAS,
            time: MAX_TIME,
        };
    }

    /// What came of a file's frames at one size.
    enum Made {
        All(Animation),
        /// So many frames take too much memory at this size.
        TooLarge {
            frames: usize,
        },
    }

    /// Decodes all frames of `file`, scales each to the size it is shown at and makes the
    /// escape sequences for it. Takes its time: for a blocking thread.
    pub fn prepare(file: &[u8], job: Job) -> Result<Animation, Refused> {
        prepare_within(file, job, Caps::USUAL)
    }

    pub fn prepare_within(file: &[u8], job: Job, caps: Caps) -> Result<Animation, Refused> {
        let Some(Protocol::Kitty {
            compress,
            animate: true,
        }) = job.graphics.protocol
        else {
            return Err(Refused::Failed);
        };
        let started = Instant::now();
        let shown = pixels_of_cells(job.size, job.graphics.font);
        let frames = match make(file, job, compress, shown, caps, started)? {
            Made::All(animation) => return Ok(animation),
            Made::TooLarge { frames } => frames,
        };
        let less = smaller(job, frames, caps.bytes).ok_or(Refused::TooMuch)?;
        match make(file, job, compress, less, caps, started)? {
            Made::All(animation) => Ok(animation),
            Made::TooLarge { .. } => Err(Refused::TooMuch),
        }
    }

    /// Makes all frames of `file`, `pixels` large each. Once they take too much memory
    /// they are only counted: at which size they would fit depends on how many there are.
    fn make(
        file: &[u8],
        job: Job,
        compress: bool,
        pixels: (u32, u32),
        caps: Caps,
        started: Instant,
    ) -> Result<Made, Refused> {
        let mut first: Option<(DynamicImage, u32)> = None;
        let mut later = VecDeque::new();
        let mut count = 0usize;
        for frame in frames(file, caps)? {
            // Damaged or cut off here: what came before plays. (A decoder that failed is
            // not asked again: some fail for ever.)
            let Ok(frame) = frame else { break };
            count += 1;
            if count > caps.frames || started.elapsed() > caps.time {
                return Err(Refused::TooMuch);
            }
            if memory(pixels, count) > caps.bytes {
                first = None;
                later = VecDeque::new();
                if smaller(job, count, caps.bytes).is_none() {
                    // However many more there are.
                    return Err(Refused::TooMuch);
                }
                continue;
            }
            let gap = gap(frame.delay());
            let shown = fit_to_pixels(&DynamicImage::ImageRgba8(frame.into_buffer()), pixels);
            if first.is_none() {
                first = Some((shown, gap));
            } else {
                later.push_back(transmission(job.id, &shown.into_rgba8(), gap, compress));
            }
        }
        let bytes = memory(pixels, count);
        if bytes > caps.bytes {
            return Ok(Made::TooLarge { frames: count });
        }
        let Some((first, gap)) = first.filter(|_| !later.is_empty()) else {
            return Err(Refused::Still);
        };
        Ok(Made::All(Animation {
            first: encode_fitted(first, job.size, job.id, compress).ok_or(Refused::Failed)?,
            gap,
            frames: later,
            bytes,
        }))
    }

    /// What `frames` frames of so many pixels take in the terminal.
    fn memory((width, height): (u32, u32), frames: usize) -> usize {
        let one = u64::from(width) * u64::from(height) * 4;
        usize::try_from(one)
            .unwrap_or(usize::MAX)
            .saturating_mul(frames)
    }

    /// The pixels each frame gets where `frames` of them take more than `bytes` at the size
    /// they are shown: fewer, of the same shape, for the terminal to scale up. `None` if
    /// they do not fit at half that size (in each direction) either.
    ///
    /// The terminal makes the picture as large as fits into its cells and puts it into the
    /// middle of them, so another shape would leave a border. And it does so for each row
    /// of cells by itself; Ghostty cuts the row's part out of the picture in whole pixels.
    /// So each row of cells has a whole number of the picture's pixels, or the rows would
    /// not meet, and the width is the one that goes with it. That is rounded: of the sizes
    /// that fit, down to an eighth less than the largest, the first one is taken that is off
    /// by no more than a quarter of a pixel on the screen, or else the one that is off by the
    /// least.
    pub(super) fn smaller(job: Job, frames: usize, bytes: usize) -> Option<(u32, u32)> {
        let (width, _) = pixels_of_cells(job.size, job.graphics.font);
        let (rows, tall) = (u32::from(job.size.1), u32::from(job.graphics.font.1));
        let mut largest = None;
        let mut best: Option<((u32, u32), f64)> = None;
        for row in (tall.div_ceil(2)..tall).rev() {
            let exact = f64::from(width) * f64::from(row) / f64::from(tall);
            let pixels = (exact.round() as u32, rows * row);
            if pixels.0 == 0 || memory(pixels, frames) > bytes {
                continue;
            }
            if row * 8 < *largest.get_or_insert(row) * 7 {
                break;
            }
            let off = (f64::from(pixels.0) - exact).abs() * f64::from(tall) / f64::from(row);
            if off <= 0.25 {
                return Some(pixels);
            }
            if best.is_none_or(|(_, least)| off < least) {
                best = Some((pixels, off));
            }
        }
        best.map(|(pixels, _)| pixels)
    }

    /// The frames of a file, each composed to the whole picture as the format says (what
    /// is left of the one before, transparency, a part of the picture only). A file of
    /// another kind, or with one picture, is still.
    fn frames(file: &[u8], caps: Caps) -> Result<Frames<'_>, Refused> {
        let reader = Cursor::new(file);
        let mut limits = Limits::default();
        limits.max_alloc = Some(caps.canvas.saturating_mul(ALLOC_PER_PIXEL));
        let failed = |_| Refused::Failed;
        let fits = |(width, height): (u32, u32)| {
            if width == 0 || height == 0 {
                Err(Refused::Failed)
            } else if u64::from(width) * u64::from(height) > caps.canvas {
                Err(Refused::TooMuch)
            } else {
                Ok(())
            }
        };
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageFormat")]
        match image::guess_format(file).map_err(failed)? {
            ImageFormat::Gif => {
                let mut decoder = GifDecoder::new(reader).map_err(failed)?;
                fits(decoder.dimensions())?;
                decoder.set_limits(limits).map_err(failed)?;
                Ok(decoder.into_frames())
            }
            ImageFormat::WebP => {
                let mut decoder = WebPDecoder::new(reader).map_err(failed)?;
                fits(decoder.dimensions())?;
                decoder.set_limits(limits).map_err(failed)?;
                if decoder.has_animation() {
                    Ok(decoder.into_frames())
                } else {
                    Err(Refused::Still)
                }
            }
            ImageFormat::Png => {
                let decoder = PngDecoder::with_limits(reader, limits).map_err(failed)?;
                fits(decoder.dimensions())?;
                if decoder.is_apng().map_err(failed)? {
                    Ok(decoder.apng().map_err(failed)?.into_frames())
                } else {
                    Err(Refused::Still)
                }
            }
            _ => Err(Refused::Still),
        }
    }

    /// How long a frame is shown, in milliseconds.
    pub(super) fn gap(delay: Delay) -> u32 {
        let stated = Duration::from(delay).as_millis();
        if stated < SHORTEST_GAP {
            USUAL_GAP
        } else {
            // The protocol's numbers have a sign.
            u32::try_from(stated)
                .unwrap_or(u32::MAX)
                .min(i32::MAX as u32)
        }
    }

    /// The escape sequences that add one frame to picture `id`. Every one of them has at
    /// most [`CHUNK`] characters of data and ends with `ESC \`, so that they can go out one
    /// by one with text between them.
    pub(super) fn transmission(id: u32, pixels: &RgbaImage, gap: u32, compress: bool) -> Vec<u8> {
        let (width, height) = pixels.dimensions();
        // As the pictures that do not move.
        let packed = (compress && width.saturating_mul(height) > COMPRESS_ABOVE)
            .then(|| zlib(pixels.as_raw()))
            .flatten();
        let how = if packed.is_some() { ",o=z" } else { "" };
        let data = packed.as_deref().unwrap_or(pixels.as_raw());
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        let mut head = Some(format!(
            "a=f,q=2,i={id},t=d,z={gap},f=32,s={width},v={height}{how}"
        ));
        let mut out = Vec::with_capacity(data.len() + (data.len() / CHUNK + 4) * 24);
        let mut chunks = data.as_bytes().chunks(CHUNK).peekable();
        while let Some(chunk) = chunks.next() {
            let more = if chunks.peek().is_some() { '1' } else { '0' };
            let head = head.take();
            let head = head.as_deref().unwrap_or("a=f,q=2");
            out.extend_from_slice(format!("\x1b_G{head},m={more};").as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\x1b\\");
        }
        out
    }

    /// The zlib stream `o=z` stands for. Fast rather than small, as for the pictures that
    /// do not move.
    fn zlib(raw: &[u8]) -> Option<Vec<u8>> {
        let mut out = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(raw).ok()?;
        out.finish().ok()
    }
}

#[cfg(test)]
mod tests;
