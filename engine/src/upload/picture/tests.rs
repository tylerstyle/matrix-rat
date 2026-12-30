use std::io::Cursor;

use super::{
    MAX_VIDEO_THUMBNAIL_BYTES, Picture, SmallVersionBox, SmallVersionProbe, THUMBNAIL, header,
    picture, probe_small_version_box, size, small_version_box,
};
use crate::files::{BrowserThumbnail, Source};
use crate::images::{BlurHash, MAX_DECODE_SIDE};
use crate::picture_metadata::Metadata;
use crate::upload::tests::{browser_jpeg, jpeg_of, png, turned};
use crate::upload::{Small, prepare_source, prepared};

/// A PNG whose header says `width`×`height` (RGB), with no pixels after it: what a
/// header read takes for a picture of that size, without a picture's memory.
fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let sum = crc(&out[start..]);
        out.extend_from_slice(&sum.to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    // 8 bits, RGB, deflate, no filter method beyond the standard, not interlaced.
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(
        &mut out,
        b"IDAT",
        &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
    );
    chunk(&mut out, b"IEND", &[]);
    out
}

/// A JPEG that would take more memory to decode than a picture may (768 MiB here, for a
/// file of 300 bytes) is sent as it is, without a small version.
#[test]
fn a_jpeg_that_takes_too_much_memory_is_sent_without_a_small_version() {
    let jpeg = |side, data| {
        let one_each: &[&[u8]] = &[&[1], &[2], &[3]];
        let factors = &[0x11; 3];
        crate::images::testing::made_up_jpeg(0xC0, (side, side), factors, one_each, data)
    };
    let format = image::ImageFormat::Jpeg;
    let large = picture(&jpeg(8192, 8), format, true).unwrap();
    assert_eq!((large.width, large.height), (8192, 8192));
    assert!(large.thumbnail.is_none() && large.blurhash.is_none());
    let usual = picture(&jpeg(1600, 200 * 200 / 4), format, true).unwrap();
    assert_eq!((usual.width, usual.height), (1600, 1600));
    assert!(usual.thumbnail.is_some() && usual.blurhash.is_some());
}

/// The blurred preview is made of the pixels decoded for the small version, turned
/// upright as they are, and whether or not that version is worth sending; a picture
/// that is its own small version is not decoded for it.
#[test]
fn a_picture_made_smaller_to_send_gets_a_blurred_preview() {
    let made = |bytes: Vec<u8>| {
        prepared(
            "a.png".to_owned(),
            bytes,
            None,
            None,
            Small::Decode,
            Metadata::Keep,
        )
        .unwrap()
        .picture
        .unwrap()
    };
    let shape = |picture: &Picture| {
        let hash = picture.blurhash.as_ref()?;
        hash.as_str().chars().next()
    };
    // 4 by 3 waves, and 3 by 4 for one higher than wide.
    assert_eq!(shape(&made(png(1200, 700))), Some('L'));
    assert_eq!(shape(&made(png(700, 1200))), Some('T'));
    let wanted = BlurHash::of(&crate::images::demo_picture(1200, 700).thumbnail(800, 600));
    assert_eq!(made(png(1200, 700)).blurhash, wanted);
    // One colour compresses so well that a small version saves nothing.
    let mut flat = Vec::new();
    image::DynamicImage::ImageLuma8(image::GrayImage::new(1200, 700))
        .write_to(&mut Cursor::new(&mut flat), image::ImageFormat::Png)
        .unwrap();
    let flat = made(flat);
    assert!(flat.thumbnail.is_none());
    assert_eq!(shape(&flat), Some('L'));
    assert_eq!(shape(&made(png(400, 300))), None);
}

/// The browser's small version of a picture is checked as a video's poster is, and
/// goes only if it saves anything; a picture small enough is its own.
#[test]
fn a_small_version_from_the_browser_is_checked() {
    let large = png(1200, 700);
    let kept = |small: &BrowserThumbnail| {
        prepared(
            "a.png".to_owned(),
            large.clone(),
            None,
            None,
            Small::Given(Some(small)),
            Metadata::Keep,
        )
        .unwrap()
        .picture
        .map(|picture| {
            // Its blurred preview counts where it is one of the kind, worth sending
            // itself or not.
            assert_eq!(picture.blurhash.is_some(), small.within_bounds());
            picture.thumbnail.is_some()
        })
        .unwrap()
    };
    assert!(kept(&browser_jpeg(800, 466, 2_000)));
    // Outside the box, empty, too large, or not the type it says.
    assert!(!kept(&browser_jpeg(THUMBNAIL.0 + 1, 466, 2_000)));
    assert!(!kept(&browser_jpeg(0, 466, 2_000)));
    assert!(!kept(&BrowserThumbnail {
        bytes: Vec::new().into(),
        ..browser_jpeg(800, 466, 2_000)
    }));
    assert!(!kept(&browser_jpeg(
        800,
        466,
        MAX_VIDEO_THUMBNAIL_BYTES + 1
    )));
    assert!(!kept(&BrowserThumbnail {
        mime: "image/png",
        ..browser_jpeg(800, 466, 2_000)
    }));
    assert!(!kept(&BrowserThumbnail {
        mime: "image/webp",
        ..browser_jpeg(800, 466, 2_000)
    }));
    // No smaller than the picture itself: not worth sending along.
    assert!(!kept(&browser_jpeg(800, 466, large.len())));
    // A picture that fits the box is its own small version.
    let fits = prepared(
        "b.png".to_owned(),
        png(400, 300),
        None,
        None,
        Small::Given(Some(&browser_jpeg(400, 300, 100))),
        Metadata::Keep,
    )
    .unwrap();
    let fits = fits.picture.unwrap();
    assert!(fits.thumbnail.is_none() && fits.blurhash.is_none());
    // Through the source the browser hands over.
    let source = Source::Bytes {
        name: "c.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png(1200, 700).into(),
        video: None,
        small: Some(browser_jpeg(800, 466, 2_000)),
    };
    let small = prepare_source(&source, Metadata::Keep, None)
        .unwrap()
        .picture
        .unwrap()
        .thumbnail
        .unwrap();
    assert_eq!((small.width, small.height), (800, 466));
}

/// What the browser makes a small version at: read from the header alone, only for
/// a picture sent as one, larger than the box and within what the browser decodes.
#[test]
fn the_small_version_box_comes_from_the_header() {
    assert_eq!(
        small_version_box(&png(1200, 700)),
        Some(SmallVersionBox {
            width: 800,
            height: 466,
            original: (1200, 700),
            alpha: true,
        })
    );
    let mut jpeg = Vec::new();
    crate::images::demo_picture(600, 1200)
        .to_rgb8()
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut jpeg, 80,
        ))
        .unwrap();
    assert_eq!(
        small_version_box(&jpeg),
        Some(SmallVersionBox {
            width: 300,
            height: 600,
            original: (600, 1200),
            alpha: false,
        })
    );
    // Its own small version, or no picture at all.
    assert_eq!(small_version_box(&png(800, 600)), None);
    assert_eq!(small_version_box(b"just some text"), None);
    // A 48 MP photo (8064×6048): its header alone, the box as for any.
    assert_eq!(
        small_version_box(&png_header_only(8064, 6048)),
        Some(SmallVersionBox {
            width: 800,
            height: 600,
            original: (8064, 6048),
            alpha: false,
        })
    );
    // Beyond what the browser decodes outside wasm memory (50 MP): none.
    assert_eq!(small_version_box(&png_header_only(8192, 6400)), None);

    // A photo taken with the camera on its side: the box as it is meant to be seen.
    assert_eq!(
        small_version_box(&turned(&jpeg_of(1200, 700))),
        Some(SmallVersionBox {
            width: 350,
            height: 600,
            original: (700, 1200),
            alpha: false,
        })
    );

    // A GIF is decoded as far as its first frame reaches, past its screen if so: a
    // small screen with a frame beyond 50 MP has none.
    use crate::images::testing::gif_with_frame;
    assert_eq!(
        small_version_box(&gif_with_frame((1000, 1000), (0, 0), (1000, 1000))),
        Some(SmallVersionBox {
            width: 600,
            height: 600,
            original: (1000, 1000),
            alpha: true,
        })
    );
    assert_eq!(
        small_version_box(&gif_with_frame((1000, 1000), (0, 0), (16_000, 16_000))),
        None
    );
}

/// A JPEG's size is read in place, without the decoder (which copies the whole file
/// first), and comes out as the decoder's: turned as it is meant to be seen, and
/// none beyond the bounds or without a frame.
#[test]
fn a_jpegs_size_is_read_in_place_as_its_decoder_reads_it() {
    use image::ImageFormat::Jpeg;
    let shown = |bytes: &[u8]| size(bytes, Jpeg).map(|size| (size.shown, size.alpha));
    let decoder = |bytes: &[u8]| header(bytes, Jpeg).map(|header| (header.shown, false));
    for jpeg in [
        jpeg_of(40, 20),
        turned(&jpeg_of(40, 20)),
        jpeg_of(1200, 700),
    ] {
        assert!(shown(&jpeg).is_some());
        assert_eq!(shown(&jpeg), decoder(&jpeg));
    }
    assert_eq!(shown(&turned(&jpeg_of(40, 20))), Some(((20, 40), false)));
    // A frame wider than any picture shown, by its header.
    let mut wide = jpeg_of(40, 20);
    let frame = wide
        .windows(2)
        .position(|marker| marker == [0xff, 0xc0])
        .unwrap();
    wide[frame + 7..frame + 9].copy_from_slice(&(MAX_DECODE_SIDE as u16 + 1).to_be_bytes());
    assert_eq!(shown(&wide), None);
    assert_eq!(decoder(&wide), None);
    // Cut before its frame, or not a JPEG: nothing.
    assert_eq!(shown(&jpeg_of(40, 20)[..frame]), None);
    assert_eq!(shown(b"\xff\xd8 not much"), None);
}

/// Discriminates `uploads N5`: a truncated VP8X extended WebP whose trailing EXIF chunk
/// sits past the 256 KiB prefix returns `HeaderIncomplete` (even though `imagesize`
/// reads the VP8X canvas dimensions), while already-small images return `FitsBox` and
/// unsupported/corrupt/oversized files return `Unsupported`.
#[test]
fn probe_small_version_box_classifies_vp8x_incomplete_fits_and_unsupported() {
    // Build a valid 1000×800 lossless WebP, then wrap its VP8L chunk in a VP8X
    // container advertising an EXIF chunk at the end.
    let mut raw_webp = Vec::new();
    let img = image::RgbaImage::from_pixel(1000, 800, image::Rgba([20, 40, 60, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut raw_webp), image::ImageFormat::WebP)
        .unwrap();
    assert_eq!(&raw_webp[..4], b"RIFF");
    assert_eq!(&raw_webp[8..12], b"WEBP");
    let vp8_chunk = &raw_webp[12..];

    // Minimal valid little-endian TIFF EXIF chunk (Orientation = 1).
    let exif_payload: &[u8] = &[
        b'I', b'I', 42, 0, 8, 0, 0, 0, // TIFF header, IFD0 at 8
        1, 0, // 1 entry
        0x12, 0x01, // tag 0x0112 (Orientation)
        3, 0, // SHORT
        1, 0, 0, 0, // count 1
        1, 0, 0, 0, // value 1
        0, 0, 0, 0, // next IFD = 0
    ];
    let mut body = Vec::new();
    // VP8X chunk: flags = 0x08 (EXIF) | 0x10 (alpha), canvas 1000×800 (stored minus 1).
    body.extend_from_slice(b"VP8X");
    body.extend_from_slice(&10u32.to_le_bytes());
    body.push(0x08 | 0x10);
    body.extend_from_slice(&[0, 0, 0]);
    body.extend_from_slice(&999u32.to_le_bytes()[..3]);
    body.extend_from_slice(&799u32.to_le_bytes()[..3]);
    body.extend_from_slice(vp8_chunk);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    let exif_offset = 12 + body.len();
    body.extend_from_slice(b"EXIF");
    body.extend_from_slice(&(exif_payload.len() as u32).to_le_bytes());
    body.extend_from_slice(exif_payload);

    let mut vp8x = Vec::with_capacity(12 + body.len());
    vp8x.extend_from_slice(b"RIFF");
    vp8x.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
    vp8x.extend_from_slice(b"WEBP");
    vp8x.extend_from_slice(&body);

    // Truncated right before the trailing EXIF chunk: `imagesize` parses VP8X (1000×800),
    // but `image-webp` cannot find EXIF -> MUST return `HeaderIncomplete` (triggers retry).
    let prefix = &vp8x[..exif_offset];
    assert!(crate::images::check_browser_bitmap_header(prefix).is_ok());
    assert_eq!(
        probe_small_version_box(prefix, vp8x.len() as u64),
        SmallVersionProbe::HeaderIncomplete
    );
    // Full VP8X bytes resolve to NeedsResize(750×600).
    assert_eq!(
        probe_small_version_box(&vp8x, vp8x.len() as u64),
        SmallVersionProbe::NeedsResize(SmallVersionBox {
            width: 750,
            height: 600,
            original: (1000, 800),
            alpha: true,
        })
    );

    // JPEG cut before SOF returns HeaderIncomplete on prefix, NeedsResize on full bytes.
    let large_jpg = jpeg_of(1200, 900);
    let sof = large_jpg
        .windows(2)
        .position(|m| m == [0xff, 0xc0])
        .unwrap();
    assert_eq!(
        probe_small_version_box(&large_jpg[..sof], large_jpg.len() as u64),
        SmallVersionProbe::HeaderIncomplete
    );
    assert!(matches!(
        probe_small_version_box(&large_jpg, large_jpg.len() as u64),
        SmallVersionProbe::NeedsResize(_)
    ));

    // R3-12: PNG with > 256 KiB of ancillary chunks (iTXt/ICC/C2PA) before IDAT returns
    // HeaderIncomplete on the 256 KiB prefix and NeedsResize on the full file.
    let mut big_png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        1000,
        800,
        image::Rgba([10, 20, 30, 255]),
    ))
    .write_to(&mut Cursor::new(&mut big_png), image::ImageFormat::Png)
    .unwrap();
    let idat_pos = big_png.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
    let pad_payload = vec![b'a'; 270_000];
    let mut padded_png = Vec::with_capacity(big_png.len() + pad_payload.len() + 12);
    padded_png.extend_from_slice(&big_png[..idat_pos]);
    padded_png.extend_from_slice(&(pad_payload.len() as u32).to_be_bytes());
    padded_png.extend_from_slice(b"tEXt");
    padded_png.extend_from_slice(&pad_payload);
    // Compute valid CRC-32 over chunk type + payload so `png` accepts the full file.
    let mut crc: u32 = 0xffff_ffff;
    for &b in b"tEXt".iter().chain(pad_payload.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    padded_png.extend_from_slice(&(!crc).to_be_bytes());
    padded_png.extend_from_slice(&big_png[idat_pos..]);
    assert_eq!(
        probe_small_version_box(&padded_png[..256 * 1024], padded_png.len() as u64),
        SmallVersionProbe::HeaderIncomplete
    );
    assert!(matches!(
        probe_small_version_box(&padded_png, padded_png.len() as u64),
        SmallVersionProbe::NeedsResize(SmallVersionBox {
            width: 750,
            height: 600,
            ..
        })
    ));

    // Already-small image returns FitsBox (no retry).
    let small_jpg = jpeg_of(400, 300);
    assert_eq!(
        probe_small_version_box(&small_jpg, small_jpg.len() as u64),
        SmallVersionProbe::FitsBox
    );

    // Non-image, corrupt, and decompression-bomb headers return Unsupported (no retry).
    assert_eq!(
        probe_small_version_box(b"%PDF-1.7 fake document", 1_000_000),
        SmallVersionProbe::Unsupported
    );
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bomb.extend_from_slice(&13u32.to_be_bytes());
    bomb.extend_from_slice(b"IHDR");
    bomb.extend_from_slice(&20_000u32.to_be_bytes());
    bomb.extend_from_slice(&20_000u32.to_be_bytes());
    bomb.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        probe_small_version_box(&bomb, 1_000_000),
        SmallVersionProbe::Unsupported
    );
}
