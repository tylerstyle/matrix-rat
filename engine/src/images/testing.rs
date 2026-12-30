//! For tests: made-up pictures and files, and what the terminals can do that they are drawn in.

use std::sync::Arc;

use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use super::{Decoded, Graphics, Protocol, demo_picture};
use crate::model::{ImageInfo, ImageSource, MediaRef};

/// A small JPEG that says it is large: a frame header of `process` with components of
/// these sampling `factors`, then a scan of `data` zero bytes for each entry of `scans`
/// (the ids of its components, from 1). Each block takes a zero bit in a progressive
/// one's scans, two in a baseline one's.
pub fn made_up_jpeg(
    process: u8,
    (width, height): (u16, u16),
    factors: &[u8],
    scans: &[&[u8]],
    data: usize,
) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
    out.extend([1; 64]);
    for table in [0x00, 0x10] {
        out.extend([0xFF, 0xC4, 0, 20, table, 1]);
        out.extend([0; 16]);
    }
    let count = u8::try_from(factors.len()).unwrap();
    out.extend([0xFF, process, 0, 8 + 3 * count, 8]);
    out.extend(height.to_be_bytes());
    out.extend(width.to_be_bytes());
    out.push(count);
    for (id, &factors) in (1u8..).zip(factors) {
        out.extend([id, factors, 0]);
    }
    for scan in scans {
        let count = u8::try_from(scan.len()).unwrap();
        out.extend([0xFF, 0xDA, 0, 6 + 2 * count, count]);
        out.extend(scan.iter().flat_map(|&id| [id, 0]));
        // A progressive one's scans have the first value of each block (`DC`).
        out.extend([0, if process == 0xC2 { 0 } else { 63 }, 0]);
        out.extend(std::iter::repeat_n(0, data));
    }
    out.extend([0xFF, 0xD9]);
    out
}

/// A picture message's info pointing at a made-up Matrix file.
pub fn remote_image(key: &str, dimensions: Option<(u32, u32)>) -> ImageInfo {
    ImageInfo {
        key: key.to_owned(),
        source: ImageSource::Matrix(Box::new(MediaRef {
            full: MediaSource::Plain(OwnedMxcUri::from(key)),
            thumbnail: None,
        })),
        name: "cat.png".to_owned(),
        caption: None,
        dimensions,
        size: Some(2048),
        mime: Some("image/png".to_owned()),
        sticker: false,
        blurhash: None,
        animated: None,
    }
}

pub fn decoded(width: u32, height: u32) -> Decoded {
    Decoded {
        pixels: Arc::new(demo_picture(width, height)),
        original: (width, height),
        moves: false,
    }
}

pub fn kitty() -> Graphics {
    Graphics {
        protocol: Some(Protocol::Kitty {
            compress: false,
            animate: false,
        }),
        font: (10, 20),
    }
}

/// A terminal that also plays the pictures that move.
pub fn kitty_that_plays() -> Graphics {
    Graphics {
        protocol: Some(Protocol::Kitty {
            compress: false,
            animate: true,
        }),
        ..kitty()
    }
}

/// A GIF of a `screen` whose one frame is `frame` (width, height) at `at` (left, top);
/// its image data is empty, which the header check never reads.
pub fn gif_with_frame(screen: (u16, u16), at: (u16, u16), frame: (u16, u16)) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&screen.0.to_le_bytes());
    gif.extend_from_slice(&screen.1.to_le_bytes());
    // A global colour table of two entries, background 0, no aspect ratio.
    gif.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    gif.push(0x2c);
    for value in [at.0, at.1, frame.0, frame.1] {
        gif.extend_from_slice(&value.to_le_bytes());
    }
    // No local colour table; LZW minimum code size 2; no data; the trailer.
    gif.extend_from_slice(&[0, 2, 0, 0x3b]);
    gif
}
