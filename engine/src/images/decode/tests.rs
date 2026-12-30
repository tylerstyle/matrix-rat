use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};

use super::{
    DEADLINE_CHECK_STRIDE, DeadlineCursor, Instant, JpegScaledError, TIMED_OUT_REASON, decode,
    decode_jpeg_scaled, decode_within,
};
use crate::images::tests::{
    ANIMATED, FIRST, SECOND, animated_gif, animated_png, animated_webp, crc32, same_colour,
};
use crate::images::{
    DecodeLimits, EMOTE_PIXELS, FULL_PIXELS, MAX_DECODE_SIDE, THUMBNAIL_PIXELS, demo_picture,
};

#[test]
fn decoding_scales_down_and_refuses_bombs_and_junk() {
    let mut png = Vec::new();
    demo_picture(1000, 500)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let decoded = decode(&png, THUMBNAIL_PIXELS).unwrap();
    assert_eq!(decoded.original, (1000, 500));
    assert_eq!(
        (decoded.pixels.width(), decoded.pixels.height()),
        (640, 320)
    );
    // Small enough: left as it is.
    let decoded = decode(&png, FULL_PIXELS).unwrap();
    assert_eq!(
        (decoded.pixels.width(), decoded.pixels.height()),
        (1000, 500)
    );

    assert!(decode(b"not a picture at all", THUMBNAIL_PIXELS).is_err());
    assert!(decode(&png[..png.len() / 2], THUMBNAIL_PIXELS).is_err());
    assert!(decode(&[], THUMBNAIL_PIXELS).is_err());

    // A photo taken with the camera on its side is turned upright: the file is
    // 40x20 with a note saying "rotate by 90 degrees".
    let mut jpeg = Vec::new();
    demo_picture(40, 20)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
        .unwrap();
    let mut exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
    exif.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    let mut turned = jpeg[..2].to_vec();
    turned.extend(&exif);
    turned.extend(&jpeg[2..]);
    assert_eq!(decode(&jpeg, FULL_PIXELS).unwrap().original, (40, 20));
    assert_eq!(decode(&turned, FULL_PIXELS).unwrap().original, (20, 40));

    // A grey picture needs one byte per pixel in the file's own format but four
    // once it is turned or scaled: 16384x4100 passes as 67 MB of grey and must
    // still be refused. (Only the header is real; nothing is read beyond it.)
    let mut grey = Vec::new();
    DynamicImage::new_luma8(4, 4)
        .write_to(&mut Cursor::new(&mut grey), image::ImageFormat::Png)
        .unwrap();
    grey[16..20].copy_from_slice(&16_384u32.to_be_bytes());
    grey[20..24].copy_from_slice(&4_100u32.to_be_bytes());
    let crc = crc32(&grey[12..29]);
    grey[29..33].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(
        decode(&grey, THUMBNAIL_PIXELS).err().as_deref(),
        Some("too large to show")
    );
    // The same header with a size that is allowed gets past that check (and then
    // fails on the missing pixels), so it is the size that was refused above.
    grey[16..20].copy_from_slice(&1_000u32.to_be_bytes());
    let crc = crc32(&grey[12..29]);
    grey[29..33].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(
        decode(&grey, THUMBNAIL_PIXELS).err().as_deref(),
        Some("the file is damaged")
    );

    // A small file that unpacks into something enormous is refused.
    let mut bomb = Vec::new();
    DynamicImage::new_luma8(MAX_DECODE_SIDE + 1, 1)
        .write_to(&mut Cursor::new(&mut bomb), image::ImageFormat::Png)
        .unwrap();
    assert!(bomb.len() < 1000);
    assert_eq!(
        decode(&bomb, THUMBNAIL_PIXELS).err().as_deref(),
        Some("too large to show")
    );
}

/// An animated sticker (GIF, animated PNG, animated WebP) is shown as a still
/// picture: its first frame. (That the later frames are not read is shown for the
/// GIF only, by cutting it off inside its second frame.)
#[test]
fn an_animated_picture_is_shown_as_its_first_frame() {
    use image::AnimationDecoder;

    // What is tested are animations: each file holds two frames.
    let gif = animated_gif();
    let frames = image::codecs::gif::GifDecoder::new(Cursor::new(&gif))
        .unwrap()
        .into_frames()
        .count();
    assert_eq!(frames, 2);
    let png = animated_png();
    let frames = image::codecs::png::PngDecoder::new(Cursor::new(&png))
        .unwrap()
        .apng()
        .unwrap()
        .into_frames()
        .map(|frame| frame.unwrap().into_buffer().get_pixel(0, 0).0)
        .collect::<Vec<_>>();
    assert_eq!(frames, [FIRST.0, SECOND.0]);
    let webp = animated_webp();
    let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&webp)).unwrap();
    assert!(decoder.has_animation());
    let frames = decoder
        .into_frames()
        .map(|frame| frame.unwrap().into_buffer().get_pixel(0, 0).0)
        .collect::<Vec<_>>();
    // Laying a frame on the canvas rounds its colours: a shade off is the same.
    assert_eq!(frames.len(), 2);
    assert!(same_colour(frames[0], FIRST) && same_colour(frames[1], SECOND));

    for (kind, file) in [("gif", &gif), ("png", &png), ("webp", &webp)] {
        let decoded = decode(file, THUMBNAIL_PIXELS).unwrap_or_else(|why| panic!("{kind}: {why}"));
        assert_eq!(decoded.original, ANIMATED, "{kind}");
        let shown = decoded.pixels.to_rgba8();
        for (x, y) in [(0, 0), (ANIMATED.0 - 1, ANIMATED.1 - 1)] {
            let pixel = shown.get_pixel(x, y).0;
            let close = same_colour(pixel, FIRST);
            assert!(close, "{kind} at {x},{y}: {pixel:?}");
        }
    }

    // A GIF cut off inside its second frame still shows its first: the rest of
    // the file is not looked at.
    let cut = &gif[..gif.len() - 12];
    assert_eq!(decode(cut, THUMBNAIL_PIXELS).unwrap().original, ANIMATED);
}

/// The canvas of an animation is what has to fit into memory, however small its
/// frames and its file are.
#[test]
fn an_animation_with_an_enormous_canvas_is_refused() {
    // A GIF says its canvas size in bytes 6 to 9.
    let mut gif = animated_gif();
    gif[6..8].copy_from_slice(&16_000u16.to_le_bytes());
    gif[8..10].copy_from_slice(&16_000u16.to_le_bytes());
    assert_eq!(
        decode(&gif, THUMBNAIL_PIXELS).err().as_deref(),
        Some("too large to show")
    );
    // A WebP, in its header chunk: one less than the width and the height, in
    // three bytes each, after the RIFF header (12), the chunk's own (8) and the
    // flags (4).
    let mut webp = animated_webp();
    webp[24..27].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    webp[27..30].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    assert_eq!(
        decode(&webp, THUMBNAIL_PIXELS).err().as_deref(),
        Some("too large to show")
    );
    assert!(gif.len() < 1000 && webp.len() < 1000);
}

/// A CMYK JPEG of one colour, 272 by 272, whose components are 200, 64, 58 and 220 all
/// over, with or without Adobe's segment that says how they are stored.
fn cmyk_jpeg(transform: Option<u8>) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    if let Some(transform) = transform {
        out.extend(b"\xFF\xEE\0\x0EAdobe\0\x64\0\0\0\0");
        out.extend([transform]);
    }
    out.extend([0xFF, 0xDB, 0, 67, 0]);
    out.extend([8; 64]);
    // For the first value of a block: `0` is the one before again, `10` and seven bits
    // a difference. For the others: `0` is the end of the block.
    out.extend([0xFF, 0xC4, 0, 21, 0x00, 1, 1]);
    out.extend([0; 14]);
    out.extend([0, 7]);
    out.extend([0xFF, 0xC4, 0, 20, 0x10, 1]);
    out.extend([0; 16]);
    out.extend([0xFF, 0xC0, 0, 20, 8, 1, 16, 1, 16, 4]);
    out.extend([1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0]);
    out.extend([0xFF, 0xDA, 0, 14, 4, 1, 0, 2, 0, 3, 0, 4, 0, 0, 63, 0]);
    // The differences from 128: 72, -64, -70 and 92, then the same in all other blocks.
    out.extend([0xA4, 0x27, 0xE9, 0xCA, 0xB8]);
    out.extend([0; 34 * 34 - 1]);
    out.extend([0xFF, 0xD9]);
    out
}

#[test]
fn a_reduced_cmyk_photo_has_the_colours_of_the_whole_one() {
    // As libjpeg-turbo has them: each ink times the black, for `YCCK` after its own
    // conversion.
    for (transform, colour) in [
        (None, [173, 55, 50]),
        (Some(0), [173, 55, 50]),
        (Some(2), [132, 0, 145]),
    ] {
        let jpeg = cmyk_jpeg(transform);
        for max in [FULL_PIXELS, EMOTE_PIXELS] {
            let decoded = decode(&jpeg, max).unwrap();
            assert_eq!(decoded.original, (272, 272));
            for pixel in decoded.pixels.to_rgb8().pixels() {
                let near = |(is, wanted): (&u8, &u8)| is.abs_diff(*wanted) <= 1;
                let close = pixel.0.iter().zip(&colour).all(near);
                assert!(close, "{transform:?} at {max:?}: {pixel:?}");
            }
        }
    }
}

#[test]
fn expired_decode_deadline_fails_without_fallback() {
    let mut large_jpg = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(1400, 64, image::Rgb([80, 120, 200])))
        .write_to(&mut Cursor::new(&mut large_jpg), ImageFormat::Jpeg)
        .unwrap();
    let expired = Instant::now()
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    assert!(matches!(
        decode_jpeg_scaled(
            &large_jpg,
            THUMBNAIL_PIXELS,
            DecodeLimits::NATIVE,
            Some(expired)
        ),
        Err(JpegScaledError::TimedOut)
    ));
    assert_eq!(
        decode_within(&large_jpg, THUMBNAIL_PIXELS, Some(expired))
            .err()
            .as_deref(),
        Some(TIMED_OUT_REASON)
    );
}

#[test]
fn deadline_cursor_checks_immediately_and_aborts_within_one_stride_after_expiry() {
    use std::io::Read as _;

    let data = vec![0x42u8; DEADLINE_CHECK_STRIDE * 3];
    let past = Instant::now()
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut expired = DeadlineCursor::new(&data, Some(past));
    let mut one = [0u8; 1];
    assert_eq!(
        expired.read(&mut one).unwrap_err().kind(),
        std::io::ErrorKind::TimedOut
    );

    let future = Instant::now() + std::time::Duration::from_secs(60);
    let mut cursor = DeadlineCursor::new(&data, Some(future));
    // First read succeeds before expiry.
    assert_eq!(cursor.read(&mut one).unwrap(), 1);
    // Once the deadline passes mid-stream, byte-at-a-time reads fail within one stride.
    cursor.deadline = Some(past);
    let mut reads_after_expiry = 0usize;
    loop {
        match cursor.read(&mut one) {
            Ok(1) => {
                reads_after_expiry += 1;
                assert!(
                    reads_after_expiry <= DEADLINE_CHECK_STRIDE,
                    "deadline not enforced within one stride"
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => break,
            other => panic!("unexpected read result: {other:?}"),
        }
    }
    assert!(reads_after_expiry < DEADLINE_CHECK_STRIDE);
}
