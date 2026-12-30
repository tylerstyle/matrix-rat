use super::*;
use testing::{gif_with_frame, made_up_jpeg};

/// An offset at the very end of the address space was read with `offset + 2`, an
/// overflow (a panic in debug builds) on wasm32, where a `u32` from the file reaches
/// `usize::MAX`. Natively the same is pinned with `usize::MAX` itself.
#[test]
fn exif_offsets_at_the_end_of_the_address_space_read_nothing() {
    let tiff = b"II\x2a\x00\x08\x00\x00\x00";
    assert_eq!(exif_u16(tiff, true, usize::MAX), None);
    assert_eq!(exif_u16(tiff, true, usize::MAX - 1), None);
    assert_eq!(exif_u32(tiff, true, usize::MAX - 3), None);
    assert_eq!(exif_u32(tiff, true, 4), Some(8));
    assert_eq!(exif_u16(tiff, false, 0), Some(0x4949));
    // IFD0 placed as far away as a `u32` goes: no orientation, no panic.
    let far = b"Exif\0\0II\x2a\x00\xff\xff\xff\xff";
    assert_eq!(parse_exif_orientation(far), None);
}

#[test]
fn pictures_fit_their_box_and_keep_their_shape() {
    let font = (10, 20);
    // Smaller than the box: natural size, never scaled up.
    assert_eq!(fit_cells((320, 200), font, (40, 12)), (32, 10));
    assert_eq!(fit_cells((16, 16), font, (40, 12)), (2, 1));
    // Landscape: limited by the width or by the height, whichever comes first.
    assert_eq!(fit_cells((4000, 1000), font, (40, 12)), (40, 5));
    assert_eq!(fit_cells((800, 600), font, (40, 12)), (32, 12));
    // Portrait: limited by the height.
    assert_eq!(fit_cells((600, 2400), font, (40, 12)), (6, 12));
    // Extreme shapes still get at least one cell each way.
    assert_eq!(fit_cells((10_000, 10), font, (40, 12)), (40, 1));
    assert_eq!(fit_cells((1, 100_000), font, (40, 12)), (1, 12));
    // Nonsense input does not panic or return nothing.
    assert_eq!(fit_cells((0, 0), (0, 0), (0, 0)), (1, 1));
    // A different font changes the cell count, not the shape on screen.
    assert_eq!(fit_cells((320, 200), (8, 16), (40, 12)), (39, 12));
    assert_eq!(fit_cells((320, 320), (8, 16), (40, 12)), (24, 12));
}

#[test]
fn narrow_panes_get_smaller_pictures() {
    assert_eq!(inline_limit(100), (40, 12));
    assert_eq!(inline_limit(40), (40, 12));
    assert_eq!(inline_limit(30), (30, 10));
    assert_eq!(inline_limit(12), (12, 4));
    assert_eq!(inline_limit(0), (1, 3));
}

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

/// One chunk of a PNG file: its length, its type and data, and their checksum.
pub(super) fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    let crc = crc32(&chunk[4..]);
    chunk.extend(crc.to_be_bytes());
    chunk
}

/// The chunks of a PNG file as (type, data).
pub(super) fn png_chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut chunks = Vec::new();
    let mut at = 8;
    while at + 8 <= file.len() {
        let length = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = file[at + 4..at + 8].try_into().unwrap();
        chunks.push((kind, file[at + 8..at + 8 + length].to_vec()));
        at += 12 + length;
    }
    chunks
}

pub(super) const FIRST: Rgba<u8> = Rgba([220, 30, 30, 255]);
pub(super) const SECOND: Rgba<u8> = Rgba([30, 30, 220, 255]);
pub(super) const ANIMATED: (u32, u32) = (8, 6);

/// Whether `pixel` is `colour`, give or take a shade: a GIF keeps its colours in a
/// table, and an animated WebP rounds them when a frame is laid on its canvas.
pub(super) fn same_colour(pixel: [u8; 4], colour: Rgba<u8>) -> bool {
    pixel
        .iter()
        .zip(colour.0)
        .all(|(got, want)| got.abs_diff(want) <= 12)
}

/// A GIF of two frames: the first all `FIRST`, the second all `SECOND`.
pub(super) fn animated_gif() -> Vec<u8> {
    let mut gif = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
        encoder
            .encode_frames([FIRST, SECOND].map(|colour| {
                image::Frame::new(RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour))
            }))
            .unwrap();
    }
    gif
}

/// The same as an animated PNG: the picture of a plain PNG is the first frame, the
/// second one follows in the chunks that only an animation has.
pub(super) fn animated_png() -> Vec<u8> {
    let still = |colour| {
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    };
    let (first, second) = (still(FIRST), still(SECOND));
    let frame_control = |sequence: u32| {
        let mut data = sequence.to_be_bytes().to_vec();
        data.extend(ANIMATED.0.to_be_bytes());
        data.extend(ANIMATED.1.to_be_bytes());
        // At the top left corner, a tenth of a second, drawn over what was there.
        data.extend([0u8; 8]);
        data.extend(1u16.to_be_bytes());
        data.extend(10u16.to_be_bytes());
        data.extend([0u8, 0]);
        png_chunk(b"fcTL", &data)
    };
    let mut apng = first[..8].to_vec();
    for (kind, data) in png_chunks(&first) {
        match &kind {
            b"IHDR" => {
                apng.extend(png_chunk(&kind, &data));
                // Two frames, played for ever.
                apng.extend(png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
                apng.extend(frame_control(0));
            }
            b"IEND" => {}
            _ => apng.extend(png_chunk(&kind, &data)),
        }
    }
    apng.extend(frame_control(1));
    let mut sequence = 2u32;
    for (kind, data) in png_chunks(&second) {
        if &kind == b"IDAT" {
            let mut frame = sequence.to_be_bytes().to_vec();
            frame.extend(data);
            apng.extend(png_chunk(b"fdAT", &frame));
            sequence += 1;
        }
    }
    apng.extend(png_chunk(b"IEND", &[]));
    apng
}

/// One chunk of a WebP file: its type, its length and its data, padded to an even
/// length.
fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = kind.to_vec();
    chunk.extend((data.len() as u32).to_le_bytes());
    chunk.extend(data);
    if !data.len().is_multiple_of(2) {
        chunk.push(0);
    }
    chunk
}

/// The same as an animated WebP: two frames that each fill the canvas.
pub(super) fn animated_webp() -> Vec<u8> {
    // The picture data of a still WebP of one colour, as the frames hold it.
    let still = |colour| {
        let mut webp = Vec::new();
        let pixels = RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour);
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(
                pixels.as_raw(),
                ANIMATED.0,
                ANIMATED.1,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        assert_eq!(&webp[12..16], b"VP8L");
        let length = u32::from_le_bytes(webp[16..20].try_into().unwrap()) as usize;
        webp[20..20 + length].to_vec()
    };
    let three = |value: u32| value.to_le_bytes()[..3].to_vec();
    let frame = |colour| {
        // At the top left corner, as large as the canvas, a tenth of a second.
        let mut data = [three(0), three(0)].concat();
        data.extend(three(ANIMATED.0 - 1));
        data.extend(three(ANIMATED.1 - 1));
        data.extend(three(100));
        data.push(0);
        data.extend(riff_chunk(b"VP8L", &still(colour)));
        riff_chunk(b"ANMF", &data)
    };
    // Animated, with transparency; then the size of the canvas.
    let mut header = vec![0b0001_0010, 0, 0, 0];
    header.extend(three(ANIMATED.0 - 1));
    header.extend(three(ANIMATED.1 - 1));
    let mut body = b"WEBP".to_vec();
    body.extend(riff_chunk(b"VP8X", &header));
    // No background colour, played for ever.
    body.extend(riff_chunk(b"ANIM", &[0; 6]));
    body.extend(frame(FIRST));
    body.extend(frame(SECOND));
    let mut webp = b"RIFF".to_vec();
    webp.extend((body.len() as u32).to_le_bytes());
    webp.extend(body);
    webp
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

/// The checksum PNG uses for its chunks.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

#[test]
fn sizes_read_well() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(999), "999 B");
    assert_eq!(human_size(1500), "1.5 kB");
    assert_eq!(human_size(34_000_000), "34 MB");
    assert_eq!(human_size(1_200_000), "1.2 MB");
}

/// In a refusal the size over a limit is rounded up and the limit down, so the two
/// never read the same, nor the size less: the browser's 100 MiB, a file just over
/// it and one of 105,000,000 bytes.
#[test]
fn a_size_over_a_limit_never_reads_as_the_limit() {
    let limit = crate::files::BROWSER_SEND_LIMIT;
    assert_eq!(limit, 104_857_600);
    assert_eq!(human_size(limit), "105 MB");
    assert_eq!(human_size_down(limit), "104 MB");
    assert_eq!(human_size_up(limit + 1), "105 MB");
    assert_eq!(human_size_up(105_000_000), "105 MB");
    assert_eq!(human_size_down(105_000_000), "105 MB");
    assert_eq!(human_size_up(105_000_001), "106 MB");
    // A tenth of the unit below ten of it; exact values stay as they are.
    assert_eq!(human_size_down(1999), "1.9 kB");
    assert_eq!(human_size_up(2000), "2.0 kB");
    assert_eq!(human_size_up(2001), "2.1 kB");
    assert_eq!(human_size_up(1100), "1.1 kB");
    assert_eq!(human_size_down(1100), "1.1 kB");
    assert_eq!(human_size_down(20 * 1024 * 1024), "20 MB");
    // Rounding up into the next digit or unit reads as it.
    assert_eq!(human_size_up(9_950_001), "10 MB");
    assert_eq!(human_size_up(999_500_001), "1.0 GB");
    assert_eq!(human_size_down(999_999_999), "999 MB");
    // Bytes are shown as they are; so are the largest sizes, without overflow.
    assert_eq!(human_size_up(999), "999 B");
    assert_eq!(human_size_down(999), "999 B");
    assert_eq!(human_size_up(0), "0 B");
    assert!(human_size_up(u64::MAX).ends_with(" GB"));
    assert!(human_size_down(u64::MAX).ends_with(" GB"));
    // Over the limit, at every size around the step: never the same, never less.
    for limit in [
        999,
        1000,
        1999,
        9_999,
        10_001,
        104_857_600,
        999_999_999,
        20_971_520,
    ] {
        for size in limit + 1..limit + 3000 {
            let (shown, most) = (round_shown(size, true), round_shown(limit, false));
            assert!(shown > most, "{size} over {limit}");
            assert_ne!(
                human_size_up(size),
                human_size_down(limit),
                "{size} over {limit}"
            );
        }
    }
}

#[test]
fn demo_picture_has_colour() {
    let picture = demo_picture(80, 40).into_rgba8();
    let left = picture.get_pixel(2, 2);
    let right = picture.get_pixel(77, 2);
    let bottom = picture.get_pixel(2, 38);
    assert_ne!(left, right);
    assert_ne!(left, bottom);
    // Warm on the left, cool on the right.
    assert!(left[0] > left[2]);
    assert!(right[2] > right[0]);
}

#[test]
fn browser_decode_limits_allow_sender_thumbnails_and_refuse_large_photos() {
    // Native limits are unchanged.
    assert_eq!(DecodeLimits::NATIVE.max_side, 16_384);
    assert_eq!(DecodeLimits::NATIVE.max_alloc, 256 * 1024 * 1024);
    assert_eq!(DecodeLimits::NATIVE.too_large_reason, "too large to show");
    assert_eq!(
        DecodeLimits::BROWSER.too_large_reason,
        "too large to show here"
    );
    assert_eq!(DecodeLimits::BROWSER.max_alloc, 64 * 1024 * 1024);

    // An Element-size 800x600 JPEG sender thumbnail decodes cleanly under browser limits.
    let mut thumb = Vec::new();
    demo_picture(800, 600)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut thumb), image::ImageFormat::Jpeg)
        .unwrap();
    let decoded =
        decode_with_limits(&thumb, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER).unwrap();
    assert_eq!(decoded.original, (800, 600));
    assert!(decoded.pixels.width() <= BROWSER_THUMBNAIL_PIXELS.0);
    assert!(decoded.pixels.height() <= BROWSER_THUMBNAIL_PIXELS.1);

    // Helper: valid PNG header with custom width/height (rejected before pixel decode).
    let header_png = |w: u32, h: u32| {
        let mut png = Vec::new();
        DynamicImage::new_luma8(4, 4)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        png
    };

    // 1600x1200 (1.92 MP > 1.2 MP), 4032x3024 (12 MP), and 2049x100 (side > 2048)
    // are all refused at the header under browser limits with "too large to show here".
    for (w, h) in [(1600, 1200), (4032, 3024), (2049, 100)] {
        let png = header_png(w, h);
        assert_eq!(
            decode_with_limits(&png, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER)
                .err()
                .as_deref(),
            Some("too large to show here"),
            "{w}x{h} should be refused by browser limits"
        );
        // The same header passes native limits (failing later only on missing pixel data).
        assert_eq!(
            decode_with_limits(&png, THUMBNAIL_PIXELS, DecodeLimits::NATIVE)
                .err()
                .as_deref(),
            Some("the file is damaged"),
            "{w}x{h} should pass native limits"
        );
    }

    // Exactly at the 1.2 MP ceiling (1200x1000) passes the browser header check.
    let at_cap = header_png(1200, 1000);
    assert_eq!(
        decode_with_limits(&at_cap, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER)
            .err()
            .as_deref(),
        Some("the file is damaged")
    );

    // A 12 MP (4032x3024) camera JPEG decodes cleanly under browser limits via 1/8
    // DCT scaling for both inline thumbnails (160x120) and the viewer (480x360),
    // keeping the true original dimensions.
    let mut cam_jpg = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(4032, 3024, image::Rgb([60, 140, 210])))
        .write_to(&mut Cursor::new(&mut cam_jpg), ImageFormat::Jpeg)
        .unwrap();
    for ceiling in [BROWSER_THUMBNAIL_PIXELS, BROWSER_FULL_PIXELS] {
        let decoded = decode_with_limits(&cam_jpg, ceiling, DecodeLimits::BROWSER).unwrap();
        assert_eq!(decoded.original, (4032, 3024));
        assert!(decoded.pixels.width() <= ceiling.0);
        assert!(decoded.pixels.height() <= ceiling.1);
        assert_eq!(decoded.pixels.width(), ceiling.0);
        assert_eq!(decoded.pixels.height(), ceiling.1);
    }

    // Wide panorama JPEG (6000x600) also DCT-scales cleanly inside browser limits.
    let mut pano_jpg = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(6000, 600, image::Rgb([180, 90, 40])))
        .write_to(&mut Cursor::new(&mut pano_jpg), ImageFormat::Jpeg)
        .unwrap();
    let pano = decode_with_limits(&pano_jpg, BROWSER_FULL_PIXELS, DecodeLimits::BROWSER).unwrap();
    assert_eq!(pano.original, (6000, 600));
    assert!(pano.pixels.width() <= BROWSER_FULL_PIXELS.0);
    assert!(pano.pixels.height() <= BROWSER_FULL_PIXELS.1);

    // Portrait phone camera JPEG (4032x3024 raw pixels + EXIF Orientation 6 = Rotate90):
    // left half red, right half blue -> after Rotate90, top half is red, bottom half blue,
    // and `original` swaps to (3024, 4032).
    let mut raw_portrait = RgbImage::new(4032, 3024);
    for (x, _, pixel) in raw_portrait.enumerate_pixels_mut() {
        *pixel = if x < 2016 {
            image::Rgb([220, 30, 30])
        } else {
            image::Rgb([30, 60, 220])
        };
    }
    let mut portrait_jpg = Vec::new();
    DynamicImage::ImageRgb8(raw_portrait)
        .write_to(&mut Cursor::new(&mut portrait_jpg), ImageFormat::Jpeg)
        .unwrap();
    // Inject minimal big-endian TIFF EXIF APP1 segment with Orientation = 6 (Rotate90)
    // right after SOI (FF D8).
    let exif_app1: &[u8] = &[
        0xFF, 0xE1, 0x00, 0x22, // APP1 marker + length (34)
        b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif\0\0
        b'M', b'M', 0x00, 0x2A, // big-endian TIFF
        0x00, 0x00, 0x00, 0x08, // IFD0 offset = 8
        0x00, 0x01, // 1 IFD entry
        0x01, 0x12, // Tag 0x0112 (Orientation)
        0x00, 0x03, // Type SHORT
        0x00, 0x00, 0x00, 0x01, // Count 1
        0x00, 0x06, 0x00, 0x00, // Value 6 (Rotate90)
        0x00, 0x00, 0x00, 0x00, // Next IFD offset = 0
    ];
    let mut oriented_jpg = Vec::with_capacity(portrait_jpg.len() + exif_app1.len());
    oriented_jpg.extend_from_slice(&portrait_jpg[..2]);
    oriented_jpg.extend_from_slice(exif_app1);
    oriented_jpg.extend_from_slice(&portrait_jpg[2..]);

    let portrait =
        decode_with_limits(&oriented_jpg, BROWSER_FULL_PIXELS, DecodeLimits::BROWSER).unwrap();
    assert_eq!(portrait.original, (3024, 4032));
    assert_eq!(portrait.pixels.width(), 270);
    assert_eq!(portrait.pixels.height(), 360);
    let rgba = portrait.pixels.to_rgba8();
    let top = rgba.get_pixel(135, 60);
    let bottom = rgba.get_pixel(135, 300);
    assert!(top[0] > 180 && top[2] < 80, "top should be red: {top:?}");
    assert!(
        bottom[2] > 180 && bottom[0] < 80,
        "bottom should be blue: {bottom:?}"
    );
}

#[test]
fn browser_skip_download_policy_checks_thumbnail_and_declared_dimensions() {
    use std::io::Read;

    use matrix_sdk::ruma::MxcUri;
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypted_source = |url: &str| {
        let mut input = Cursor::new(b"x");
        let mut enc = AttachmentEncryptor::new(&mut input);
        let mut cipher = Vec::new();
        enc.read_to_end(&mut cipher).unwrap();
        let keys = enc.finish();
        MediaSource::Encrypted(Box::new(EncryptedFile::new(
            <&MxcUri>::from(url).to_owned(),
            keys.encryption_info,
            keys.hashes,
        )))
    };
    let plain_source = |url: &str| MediaSource::Plain(<&MxcUri>::from(url).to_owned());

    let make_info = |full: MediaSource,
                     thumbnail: Option<MediaSource>,
                     name: &str,
                     mime: Option<&str>,
                     dimensions: Option<(u32, u32)>| {
        ImageInfo {
            key: "mxc://example.org/photo".into(),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full,
                thumbnail: thumbnail.map(|src| (src, Some(90_000))),
            })),
            name: name.into(),
            caption: None,
            dimensions,
            size: Some(2_200_000),
            mime: mime.map(str::to_owned),
            sticker: false,
            blurhash: None,
            animated: None,
        }
    };

    // 1. Plain source with huge declared dimensions -> server thumbnail works: never skip.
    let plain_huge = make_info(
        plain_source("mxc://example.org/plain"),
        None,
        "photo.png",
        Some("image/png"),
        Some((4032, 3024)),
    );
    assert_eq!(
        browser_skip_download_reason(Platform::Browser, &plain_huge),
        None
    );

    // 2. Encrypted source WITH sender thumbnail and huge dimensions -> sender thumbnail
    //    is used for both inline and browser viewer: never skip.
    let enc_with_thumb = make_info(
        encrypted_source("mxc://example.org/enc-full"),
        Some(encrypted_source("mxc://example.org/enc-thumb")),
        "photo.png",
        Some("image/png"),
        Some((4032, 3024)),
    );
    assert_eq!(
        browser_skip_download_reason(Platform::Browser, &enc_with_thumb),
        None
    );

    // 3. Encrypted non-JPEG WITHOUT sender thumbnail: under `BROWSER_BITMAP` (50 MP /
    //    16 384 px), 12 MP PNGs are allowed for `createImageBitmap`, while >50 MP or
    //    >16 384 px skips download immediately; `browser_wasm_skip_download_reason` still
    //    enforces the 1.2 MP / 2048 px wasm half-block ceiling.
    for dims in [(800, 600), (1200, 1000), (4032, 3024), (8064, 6048)] {
        let ok = make_info(
            encrypted_source("mxc://example.org/enc-ok"),
            None,
            "shot.png",
            Some("image/png"),
            Some(dims),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &ok),
            None,
            "{dims:?} PNG should be allowed by BROWSER_BITMAP (50 MP / 16384)"
        );
    }
    for dims in [(8000, 8000), (16_385, 100), (100, 16_385), (30_000, 30_000)] {
        let huge = make_info(
            encrypted_source("mxc://example.org/enc-huge"),
            None,
            "shot.png",
            Some("image/png"),
            Some(dims),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &huge),
            Some("too large to show here"),
            "{dims:?} PNG should skip download under BROWSER_BITMAP"
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Terminal, &huge),
            None,
            "{dims:?} must never skip on Terminal"
        );
    }
    // Wasm pixel-buffer limits (1.2 MP / 2048 px) remain separately verifiable.
    let medium_png = make_info(
        encrypted_source("mxc://example.org/enc-med"),
        None,
        "shot.png",
        Some("image/png"),
        Some((1600, 1200)),
    );
    assert_eq!(
        browser_wasm_skip_download_reason(Platform::Browser, &medium_png),
        Some("too large to show here")
    );

    // 4. Encrypted camera JPEG WITHOUT sender thumbnail: under `BROWSER_BITMAP`
    //    (50 MP / 16 384 px), <= 50 MP is allowed while > 50 MP or > 16 384 px skips.
    for dims in [(4032, 3024), (6000, 4000), (8064, 6048), (6000, 600)] {
        let cam = make_info(
            encrypted_source("mxc://example.org/enc-cam"),
            None,
            "IMG_1234.JPG",
            Some("image/jpeg"),
            Some(dims),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &cam),
            None,
            "{dims:?} JPEG should be allowed under BROWSER_BITMAP"
        );
    }
    for dims in [(8000, 8000), (12000, 9000), (20000, 1000)] {
        let mega = make_info(
            encrypted_source("mxc://example.org/enc-mega"),
            None,
            "mega.jpg",
            Some("image/jpeg"),
            Some(dims),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &mega),
            Some("too large to show here"),
            "{dims:?} JPEG exceeds BROWSER_BITMAP limits"
        );
    }

    // 5. Encrypted source WITHOUT sender thumbnail and missing dimensions (`None`) ->
    //    does not skip (falls through to download + header check).
    let enc_unknown = make_info(
        encrypted_source("mxc://example.org/enc-none"),
        None,
        "unknown.png",
        Some("image/png"),
        None,
    );
    assert_eq!(
        browser_skip_download_reason(Platform::Browser, &enc_unknown),
        None
    );

    // 6. Demo image with large dimensions -> never skips.
    let demo = ImageInfo {
        key: crate::model::DEMO_IMAGE.into(),
        source: ImageSource::Demo,
        name: "palette.png".into(),
        caption: None,
        dimensions: Some((4032, 3024)),
        size: None,
        mime: Some("image/png".into()),
        sticker: false,
        blurhash: None,
        animated: None,
    };
    assert_eq!(browser_skip_download_reason(Platform::Browser, &demo), None);
}

fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let len = (8 + payload.len()) as u32;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn minimal_heif(brand: &[u8; 4], width: u32, height: u32) -> Vec<u8> {
    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(brand);
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(brand);
    let ftyp = iso_box(b"ftyp", &ftyp_payload);

    let mut ispe_payload = vec![0u8; 4];
    ispe_payload.extend_from_slice(&width.to_be_bytes());
    ispe_payload.extend_from_slice(&height.to_be_bytes());
    let ispe = iso_box(b"ispe", &ispe_payload);
    let ipco = iso_box(b"ipco", &ispe);
    let iprp = iso_box(b"iprp", &ipco);
    let mut meta_payload = vec![0u8; 4]; // version + flags
    meta_payload.extend_from_slice(&iprp);
    let meta = iso_box(b"meta", &meta_payload);

    [ftyp, meta].concat()
}

#[test]
fn a_gif_whose_first_frame_outgrows_its_screen_is_measured_by_the_frame() {
    let too_large = DecodeLimits::BROWSER_BITMAP.too_large_reason.to_owned();
    // The review's case: a 1x1 screen carrying a 16000x16000 frame (1 GB once decoded).
    assert_eq!(
        check_browser_bitmap_header(&gif_with_frame((1, 1), (0, 0), (16_000, 16_000))),
        Err(too_large.clone())
    );
    // A frame pushed past the side limit by its offset.
    assert_eq!(
        check_browser_bitmap_header(&gif_with_frame((100, 100), (16_300, 0), (100, 100))),
        Err(too_large)
    );
    // A small frame larger than its screen: allowed, at the size the browser draws.
    assert_eq!(
        check_browser_bitmap_header(&gif_with_frame((1, 1), (0, 0), (64, 48))),
        Ok(BrowserImageHeader {
            dimensions: (64, 48),
            mime: "image/gif",
            oriented_dimensions: (64, 48),
        })
    );
    // A frame inside its screen changes nothing.
    assert_eq!(
        check_browser_bitmap_header(&gif_with_frame((320, 200), (10, 10), (64, 48)))
            .map(|header| header.dimensions),
        Ok((320, 200))
    );
    // A GIF without any frame is damaged.
    let mut no_frame = gif_with_frame((8, 8), (0, 0), (8, 8));
    no_frame.truncate(19);
    no_frame.push(0x3b);
    assert!(check_browser_bitmap_header(&no_frame).is_err());
}

#[test]
fn an_icon_file_is_not_handed_to_the_browser() {
    // One 16x16 entry of 32 bits, its data at byte 22 (never read).
    let mut ico = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
    ico.extend_from_slice(&68u32.to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.resize(22 + 68, 0);
    assert_eq!(
        check_browser_bitmap_header(&ico),
        Err("not a picture this app can read".to_owned())
    );
}

#[test]
fn browser_bitmap_header_validates_formats_exif_and_bombs_without_pixel_decode() {
    // 1. Valid PNG, WebP, GIF, BMP, JPEG.
    let mut png = Vec::new();
    demo_picture(32, 20)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    assert_eq!(
        check_browser_bitmap_header(&png).unwrap(),
        BrowserImageHeader {
            dimensions: (32, 20),
            mime: "image/png",
            oriented_dimensions: (32, 20),
        }
    );

    let mut webp = Vec::new();
    demo_picture(24, 18)
        .to_rgba8()
        .write_to(&mut Cursor::new(&mut webp), ImageFormat::WebP)
        .unwrap();
    assert_eq!(
        check_browser_bitmap_header(&webp).unwrap(),
        BrowserImageHeader {
            dimensions: (24, 18),
            mime: "image/webp",
            oriented_dimensions: (24, 18),
        }
    );

    let gif = animated_gif();
    assert_eq!(
        check_browser_bitmap_header(&gif).unwrap(),
        BrowserImageHeader {
            dimensions: ANIMATED,
            mime: "image/gif",
            oriented_dimensions: ANIMATED,
        }
    );

    let mut bmp = Vec::new();
    demo_picture(16, 12)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
        .unwrap();
    assert_eq!(
        check_browser_bitmap_header(&bmp).unwrap(),
        BrowserImageHeader {
            dimensions: (16, 12),
            mime: "image/bmp",
            oriented_dimensions: (16, 12),
        }
    );

    let mut jpg = Vec::new();
    demo_picture(40, 20)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
        .unwrap();
    assert_eq!(
        check_browser_bitmap_header(&jpg).unwrap(),
        BrowserImageHeader {
            dimensions: (40, 20),
            mime: "image/jpeg",
            oriented_dimensions: (40, 20),
        }
    );

    // 2. JPEG with EXIF Rotate90 (little-endian II* and big-endian MM*) swaps oriented_dimensions.
    let mut exif_le = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
    exif_le.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    let mut jpg_le = jpg[..2].to_vec();
    jpg_le.extend(&exif_le);
    jpg_le.extend(&jpg[2..]);
    assert_eq!(
        check_browser_bitmap_header(&jpg_le).unwrap(),
        BrowserImageHeader {
            dimensions: (40, 20),
            mime: "image/jpeg",
            oriented_dimensions: (20, 40),
        }
    );

    let exif_be: &[u8] = &[
        0xFF, 0xE1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0x00, 0x00, b'M', b'M', 0x00, 0x2A, 0x00,
        0x00, 0x00, 0x08, 0x00, 0x01, 0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x08,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let mut jpg_be = jpg[..2].to_vec();
    jpg_be.extend_from_slice(exif_be);
    jpg_be.extend_from_slice(&jpg[2..]);
    assert_eq!(
        check_browser_bitmap_header(&jpg_be).unwrap(),
        BrowserImageHeader {
            dimensions: (40, 20),
            mime: "image/jpeg",
            oriented_dimensions: (20, 40),
        }
    );

    // 3. Valid minimal HEIC and AVIF (`ftyp` + `meta/iprp/ipco/ispe`).
    let heic = minimal_heif(b"heic", 4032, 3024);
    assert_eq!(
        check_browser_bitmap_header(&heic).unwrap(),
        BrowserImageHeader {
            dimensions: (4032, 3024),
            mime: "image/heif",
            oriented_dimensions: (4032, 3024),
        }
    );
    let avif = minimal_heif(b"avif", 1920, 1080);
    assert_eq!(
        check_browser_bitmap_header(&avif).unwrap(),
        BrowserImageHeader {
            dimensions: (1920, 1080),
            mime: "image/avif",
            oriented_dimensions: (1920, 1080),
        }
    );

    // Truncated HEIC whose `ispe` box is cut short fails cleanly.
    let cut_heic = &heic[..heic.len() - 6];
    assert!(check_browser_bitmap_header(cut_heic).is_err());

    // Non-image MP4 `ftypmp42` is refused.
    let mp4 = minimal_heif(b"mp42", 1920, 1080);
    assert_eq!(
        check_browser_bitmap_header(&mp4).err().as_deref(),
        Some("not a picture this app can read")
    );

    // 4. 30000x30000 PNG refused with "too large to show here" (header only).
    let mut bomb_png = png.clone();
    bomb_png[16..20].copy_from_slice(&30_000u32.to_be_bytes());
    bomb_png[20..24].copy_from_slice(&30_000u32.to_be_bytes());
    let crc = crc32(&bomb_png[12..29]);
    bomb_png[29..33].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(
        check_browser_bitmap_header(&bomb_png).err().as_deref(),
        Some("too large to show here")
    );

    // 5. 30000x30000 JPEG refused with "too large to show here" (header only: minimal SOF0).
    let bomb_jpg: Vec<u8> = vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, // SOF0
        0x00, 0x0B, // length 11
        0x08, // 8-bit precision
        0x75, 0x30, // height = 30000
        0x75, 0x30, // width = 30000
        0x01, 0x01, 0x11, 0x00, // 1 component
        0xFF, 0xD9, // EOI
    ];
    assert_eq!(
        check_browser_bitmap_header(&bomb_jpg).err().as_deref(),
        Some("too large to show here")
    );

    // 6. >50 MP (8000x8000 = 64 MP) refused even though each side <= 16384.
    let mut mp64_png = png.clone();
    mp64_png[16..20].copy_from_slice(&8_000u32.to_be_bytes());
    mp64_png[20..24].copy_from_slice(&8_000u32.to_be_bytes());
    let crc = crc32(&mp64_png[12..29]);
    mp64_png[29..33].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(
        check_browser_bitmap_header(&mp64_png).err().as_deref(),
        Some("too large to show here")
    );

    // 7. Zero dimensions, malformed zero-length JPEG marker, and corrupt/random bytes.
    let mut zero_png = png;
    zero_png[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        check_browser_bitmap_header(&zero_png).err().as_deref(),
        Some("the file is damaged")
    );
    let bad_jpg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00, 0xFF, 0xD9];
    assert_eq!(
        check_browser_bitmap_header(&bad_jpg).err().as_deref(),
        Some("the file is damaged")
    );
    assert!(check_browser_bitmap_header(b"not a picture at all").is_err());
    assert!(check_browser_bitmap_header(&[]).is_err());
}

#[test]
fn fit_within_preserves_aspect_ratio_without_upscaling() {
    assert_eq!(fit_within((80, 60), (160, 120)), (80, 60));
    assert_eq!(fit_within((400, 200), (160, 120)), (160, 80));
    assert_eq!(fit_within((200, 400), (160, 120)), (60, 120));
    assert_eq!(fit_within((3024, 4032), (160, 120)), (90, 120));
    assert_eq!(fit_within((10_000, 1), (160, 120)), (160, 1));
    assert_eq!(fit_within((1, 10_000), (160, 120)), (1, 120));
}

#[test]
fn browser_avatar_header_rejects_decompression_bombs_and_heif_and_detects_apng() {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&1920u32.to_be_bytes());
    png.extend_from_slice(&1080u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&[0; 4]);
    let ok = check_browser_avatar_header(&png).expect("1080p un-thumbnailed avatar accepted");
    assert_eq!(ok.dimensions, (1920, 1080));
    assert!(!is_animated_png(&png));

    // 7000×7000 PNG decompression bomb (49 MP -> ~200 MB RGBA) is refused at header.
    let mut bomb = png.clone();
    bomb[16..20].copy_from_slice(&7_000u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&7_000u32.to_be_bytes());
    assert_eq!(
        check_browser_avatar_header(&bomb).err().as_deref(),
        Some("too large to show here")
    );

    // APNG (`acTL` chunk before `IDAT`) is detected so it can be frozen to frame 0.
    let mut apng = png.clone();
    apng.extend_from_slice(&8u32.to_be_bytes());
    apng.extend_from_slice(b"acTL");
    apng.extend_from_slice(&[0; 8]);
    apng.extend_from_slice(&[0; 4]);
    assert!(is_animated_png(&apng));

    // `acTL` after `IDAT` is ignored (invalid APNG); static PNG stays false.
    let mut static_png = png;
    static_png.extend_from_slice(&0u32.to_be_bytes());
    static_png.extend_from_slice(b"IDAT");
    static_png.extend_from_slice(&[0; 4]);
    assert!(!is_animated_png(&static_png));

    // Real HEIF (`ftyp heic` + `meta/iprp/ipco/ispe` 96×96): accepted as a message
    // picture (`check_browser_bitmap_header`) but REFUSED as an avatar (`images N5`).
    let heic = isobmff_image(b"heic", &[b"mif1", b"heic"], 96, 96, false);
    let heic_pic = check_browser_bitmap_header(&heic).expect("static HEIC message picture");
    assert_eq!(heic_pic.mime, "image/heif");
    assert_eq!(heic_pic.dimensions, (96, 96));
    assert_eq!(
        check_browser_avatar_header(&heic).err().as_deref(),
        Some("not a picture this app can read")
    );

    // Static AVIF (`ftyp avif`) passes both bitmap and avatar header checks, while
    // AVIF/HEIF sequences (`avis`, `msf1`, or a top-level `moov` box) are refused by
    // BOTH (`images N3`: prevents animated AVIF avatars and unchecked `moov` tracks).
    let static_avif = isobmff_image(b"avif", &[b"mif1", b"miaf"], 96, 96, false);
    let avif_avatar = check_browser_avatar_header(&static_avif).expect("static AVIF avatar");
    assert_eq!(avif_avatar.mime, "image/avif");
    assert_eq!(avif_avatar.dimensions, (96, 96));
    assert!(check_browser_bitmap_header(&static_avif).is_ok());

    // Crafted R3-6 bypass: `ftyp mif1` (compatible `avif`, `mif1`) + `meta` (64×64) +
    // 62 `free` padding boxes + trailing `moov` must STILL be refused.
    let mut padded_moov = isobmff_image(b"mif1", &[b"avif", b"mif1"], 64, 64, false);
    for _ in 0..62 {
        padded_moov.extend_from_slice(&isobmff_box(b"free", &[]));
    }
    padded_moov.extend_from_slice(&isobmff_box(b"moov", &[0; 4]));

    for bad_seq in [
        isobmff_image(b"avis", &[b"avif", b"msf1"], 64, 64, false),
        isobmff_image(b"avif", &[b"mif1", b"avis"], 64, 64, false),
        isobmff_image(b"avif", &[b"mif1", b"msf1"], 64, 64, false),
        isobmff_image(b"avif", &[b"mif1"], 64, 64, true),
        padded_moov,
    ] {
        assert_eq!(
            check_browser_avatar_header(&bad_seq).err().as_deref(),
            Some("not a picture this app can read")
        );
        assert_eq!(
            check_browser_bitmap_header(&bad_seq).err().as_deref(),
            Some("not a picture this app can read")
        );
    }
}

fn isobmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn isobmff_image(
    major: &[u8; 4],
    compat: &[&[u8; 4]],
    width: u32,
    height: u32,
    with_moov: bool,
) -> Vec<u8> {
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(major);
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    for brand in compat {
        ftyp_body.extend_from_slice(*brand);
    }
    let mut ispe_body = Vec::new();
    ispe_body.extend_from_slice(&[0u8; 4]); // version + flags
    ispe_body.extend_from_slice(&width.to_be_bytes());
    ispe_body.extend_from_slice(&height.to_be_bytes());
    let ispe = isobmff_box(b"ispe", &ispe_body);
    let ipco = isobmff_box(b"ipco", &ispe);
    let iprp = isobmff_box(b"iprp", &ipco);
    let mut meta_body = vec![0u8; 4]; // fullbox version + flags
    meta_body.extend_from_slice(&iprp);
    let meta = isobmff_box(b"meta", &meta_body);

    let mut file = isobmff_box(b"ftyp", &ftyp_body);
    file.extend_from_slice(&meta);
    if with_moov {
        file.extend_from_slice(&isobmff_box(b"moov", &[]));
    }
    file
}

/// Counted in the picture as it is sent: the rows without a transparent rest below it.
#[test]
fn the_rows_a_picture_covers_completely_are_those_it_fills() {
    let limit = (40, 12);
    for font in [(8, 16), (10, 20), (10, 22), (10, 24), (17, 34)] {
        for pixels in [
            (240, 160),
            (320, 240),
            (480, 270),
            (90, 400),
            (33, 21),
            (5, 3),
        ] {
            let size = fit_cells(pixels, font, limit);
            let picture = RgbaImage::from_pixel(pixels.0, pixels.1, Rgba([9, 9, 9, 255]));
            let cells = store::pixels_of_cells(size, font);
            let sent = store::fit_to_pixels(&picture.into(), cells).into_rgba8();
            let filled = (0..size.1).take_while(|row| {
                let last = u32::from(row + 1) * u32::from(font.1) - 1;
                sent.get_pixel(0, last).0[3] == 255
            });
            let filled = u16::try_from(filled.count()).unwrap();
            let case = format!("{pixels:?} in cells of {font:?}");
            assert_eq!(rows_covered(pixels, font, size), filled, "{case}");
        }
    }
    // As it was seen: 240 by 160 pixels end a quarter into their eighth row.
    assert_eq!(rows_covered((240, 160), (10, 22), (24, 8)), 7);
    assert_eq!(rows_covered((0, 0), (0, 0), (0, 0)), 0);
}

fn synthetic_progressive_gray_jpeg(width: u16, height: u16, total_scans: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xFF, 0xD8]); // SOI
    // DQT: table 0, 8-bit precision, all 1s.
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    out.extend(std::iter::repeat_n(1u8, 64));
    // SOF2 (progressive DCT): 1 component (grayscale).
    out.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x0B, 0x08]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    // DHT DC table 0: symbol 0 -> single 0-bit code.
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01]);
    out.extend(std::iter::repeat_n(0u8, 16));
    // DHT AC table 0: symbol 0x00 (EOB) -> single 0-bit code.
    out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01]);
    out.extend(std::iter::repeat_n(0u8, 16));
    let blocks = usize::from(width.div_ceil(8)) * usize::from(height.div_ceil(8));
    let entropy_len = blocks.div_ceil(8).max(1);
    if total_scans > 0 {
        // Scan 0: DC full scan (Ss=0, Se=0, Ah=0, Al=0).
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
        out.extend(std::iter::repeat_n(0x00u8, entropy_len));
    }
    // Remaining scans: AC full scans (Ss=1, Se=63, Ah=0, Al=0) filled with EOB symbols.
    for _ in 1..total_scans {
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00]);
        out.extend(std::iter::repeat_n(0x00u8, entropy_len));
    }
    out.extend_from_slice(&[0xFF, 0xD9]); // EOI
    out
}

const FLAT: &[u8] = &[0x11; 3];
const ONE_EACH: &[&[u8]] = &[&[1], &[2], &[3]];

/// Why a picture is refused, at the size of the full viewer and at that of a small one.
fn refused(bytes: &[u8]) -> String {
    let reason = |max| match decode_with_limits(bytes, max, DecodeLimits::NATIVE) {
        Ok(decoded) => format!("shown: {:?}", decoded.original),
        Err(reason) => reason,
    };
    let (full, small) = (reason(FULL_PIXELS), reason(EMOTE_PIXELS));
    assert_eq!(full, small);
    full
}

#[test]
fn a_small_jpeg_that_would_take_a_gigabyte_to_decode_is_refused() {
    const LARGE: (u16, u16) = (8192, 8192);
    // The components one after the other: 768 and 1,024 MiB, with a few bytes of data.
    let three = made_up_jpeg(0xC0, LARGE, FLAT, ONE_EACH, 8);
    assert_eq!(refused(&three), "too large to show");
    let four = made_up_jpeg(0xC0, LARGE, &[0x11; 4], &[&[1], &[2], &[3], &[4]], 8);
    assert_eq!(refused(&four), "too large to show");
    // So does one with a single scan that does not have all of them.
    let first = made_up_jpeg(0xC0, LARGE, &[0x11; 4], &[&[1]], 8);
    assert_eq!(refused(&first), "too large to show");
    // Progressive ones keep half of that and a little.
    let progressive = made_up_jpeg(0xC2, LARGE, FLAT, &[&[1, 2, 3]], 8);
    assert_eq!(refused(&progressive), "too large to show");
    // One with all components in its scan keeps nothing.
    let one_scan = made_up_jpeg(0xC0, LARGE, FLAT, &[&[1, 2, 3]], 8);
    assert_eq!(jpeg_kept_bytes(&one_scan, 8192, 8192), 0);
}

#[test]
fn the_memory_a_jpeg_takes_is_checked_whatever_comes_after_its_header() {
    // A last segment that is cut off: the count of the scans gives up there.
    let mut cut = made_up_jpeg(0xC0, (8192, 8192), FLAT, ONE_EACH, 8);
    cut.truncate(cut.len() - 2);
    cut.extend([0xFF, 0xE1, 0xFF, 0xFF, 0]);
    assert_eq!(jpeg_scan_bytes(&cut, MAX_JPEG_SCANS), Err(()));
    assert_eq!(refused(&cut), "too large to show");
}

#[test]
fn the_height_of_a_jpeg_that_comes_in_a_segment_of_its_own_counts() {
    // No height in the frame header, and one of 8,192 (`DNL`) right before the scan.
    let mut late = made_up_jpeg(0xC2, (8192, 0), FLAT, &[&[1, 2, 3]], 8);
    let scan = late.len() - 2 - 8 - 14;
    assert_eq!(late[scan..scan + 2], [0xFF, 0xDA]);
    late.splice(scan..scan, [0xFF, 0xDC, 0, 4, 0x20, 0x00]);
    assert_eq!(refused(&late), "too large to show");
    // And no height before the scan at all.
    let none = made_up_jpeg(0xC2, (8192, 0), &[0x22, 0x11, 0x11], &[&[1, 2, 3]], 8);
    assert_eq!(refused(&none), "the file is damaged");
}

#[test]
fn a_jpeg_that_takes_just_the_memory_it_may_is_decoded() {
    let max_alloc = 32 * 32 * 3 * 256;
    let limits = |max_alloc| DecodeLimits {
        max_alloc,
        ..DecodeLimits::NATIVE
    };
    let jpeg = made_up_jpeg(0xC0, (256, 256), FLAT, ONE_EACH, 8);
    assert_eq!(jpeg_kept_bytes(&jpeg, 256, 256), max_alloc);
    let decoded = decode_with_limits(&jpeg, FULL_PIXELS, limits(max_alloc)).unwrap();
    assert_eq!(decoded.original, (256, 256));
    let refused = decode_with_limits(&jpeg, FULL_PIXELS, limits(max_alloc - 1));
    assert_eq!(refused.err().as_deref(), Some("too large to show"));
    // With all its data it is a picture somebody has: `jpeg-decoder`, which keeps the
    // finished values only, shows it.
    let whole = made_up_jpeg(0xC0, (256, 256), FLAT, ONE_EACH, 32 * 32 * 2 / 8);
    let decoded = decode_with_limits(&whole, FULL_PIXELS, limits(max_alloc - 1)).unwrap();
    assert_eq!(decoded.original, (256, 256));
    assert_eq!(
        (decoded.pixels.width(), decoded.pixels.height()),
        (256, 256)
    );
    let four: &[&[u8]] = &[&[1], &[2], &[3], &[4]];
    let four = made_up_jpeg(0xC0, (256, 256), &[0x11; 4], four, 32 * 32 * 2 / 8);
    assert!(jpeg_kept_bytes(&four, 256, 256) > max_alloc);
    assert!(decode_with_limits(&four, FULL_PIXELS, limits(max_alloc)).is_ok());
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
fn what_a_jpeg_takes_is_worked_out_from_its_blocks() {
    const PHOTO: (u16, u16) = (4032, 3024);
    let kept = |process, size: (u16, u16), factors: &[u8], scans: &[&[u8]]| {
        let jpeg = made_up_jpeg(process, size, factors, scans, 1);
        jpeg_kept_bytes(&jpeg, size.0.into(), size.1.into())
    };
    let blocks = 504 * 378;
    let halved = &[0x22, 0x11, 0x11];
    let all: &[&[u8]] = &[&[1, 2, 3]];
    // Baseline: nothing with all components in the first scan, also a grey one's only.
    assert_eq!(kept(0xC0, PHOTO, halved, all), 0);
    assert_eq!(kept(0xC1, PHOTO, FLAT, all), 0);
    assert_eq!(kept(0xC0, PHOTO, &[0x22], &[&[1]]), 0);
    assert_eq!(kept(0xC0, PHOTO, FLAT, ONE_EACH), blocks * 3 * 256);
    assert_eq!(kept(0xC1, PHOTO, FLAT, &[&[1, 2]]), blocks * 3 * 256);
    assert_eq!(kept(0xC0, PHOTO, halved, ONE_EACH), blocks * 3 / 2 * 256);
    // Progressive always, a grey one as if it had no factors; lossless never.
    assert_eq!(kept(0xC2, PHOTO, halved, all), blocks * 3 / 2 * 136);
    assert_eq!(kept(0xC2, PHOTO, &[0x22], &[&[1]]), blocks * 136);
    assert_eq!(kept(0xC3, PHOTO, FLAT, ONE_EACH), 0);
    // Whole MCUs: 17 by 9 pixels are 2 by 1 of them at 16 by 16.
    assert_eq!(kept(0xC2, (17, 9), halved, all), 2 * 6 * 136);
    assert_eq!(kept(0xC2, (17, 9), &[0x41, 0x14, 0x11], all), 9 * 136);
    // The largest there is does not overflow.
    let most = kept(0xC0, (u16::MAX, u16::MAX), &[0x44; 4], ONE_EACH);
    assert_eq!(most, 2048 * 2048 * 64 * 256);

    // What is not an ordinary header is taken for the most there can be.
    let most = 126 * 95 * 64 * 256;
    for factor in [0x00, 0x01, 0x10, 0x51, 0x15] {
        assert_eq!(kept(0xC0, PHOTO, &[0x11, factor, 0x11], all), most);
    }
    assert_eq!(kept(0xC0, PHOTO, &[0x11; 5], all), most);
    let jpeg = made_up_jpeg(0xC0, PHOTO, halved, all, 1);
    assert_eq!(jpeg_kept_bytes(&jpeg, 4032, 3024), 0);
    assert_eq!(jpeg_kept_bytes(&jpeg, 4031, 3024), most);
    let frame = jpeg.windows(2).position(|at| at == [0xFF, 0xC0]).unwrap();
    // Another frame, a byte of nothing, a marker without a length.
    let second = jpeg[frame..frame + 19].to_vec();
    for between in [second, vec![0], vec![0xFF, 0xD0], vec![0xFF, 0x01]] {
        let mut odd = jpeg.clone();
        odd.splice(frame..frame, between);
        assert_eq!(jpeg_kept_bytes(&odd, 4032, 3024), most);
    }
    // Fill bytes before a marker are ordinary.
    let mut filled = jpeg.clone();
    filled.splice(frame..frame, [0xFF; 3]);
    assert_eq!(jpeg_kept_bytes(&filled, 4032, 3024), 0);
    // Cut off anywhere before the first scan's data, too.
    let scan = jpeg.windows(2).position(|at| at == [0xFF, 0xDA]).unwrap();
    for end in 0..scan + 14 {
        assert_eq!(jpeg_kept_bytes(&jpeg[..end], 4032, 3024), most);
    }
}

#[test]
fn a_jpeg_whose_scans_repeat_is_not_decoded_scan_by_scan() {
    // Baseline: the first component again and again before the others come.
    let again: Vec<&[u8]> = [&[1][..]; 97].into_iter().chain([&[2][..], &[3]]).collect();
    for size in [(8192, 8192), (64, 64)] {
        let jpeg = made_up_jpeg(0xC0, size, FLAT, &again, 8);
        assert_eq!(refused(&jpeg), "the file is damaged");
    }
    let once = made_up_jpeg(0xC0, (64, 64), FLAT, &[&[1], &[1], &[2], &[3]], 16);
    assert_eq!(refused(&once), "the file is damaged");
    // Scans after all components had theirs are passed over, as before.
    for scans in [
        &[&[1, 2, 3][..], &[1], &[1], &[1]],
        &[&[1][..], &[2], &[3], &[1]],
    ] {
        let jpeg = made_up_jpeg(0xC0, (64, 64), FLAT, scans, 48);
        assert_eq!(refused(&jpeg), "shown: (64, 64)");
    }
}

#[test]
fn a_progressive_jpeg_may_have_many_scans_or_be_large_but_not_both() {
    let halved = &[0x22, 0x11, 0x11];
    let hundred = [&[1, 2, 3][..]; MAX_JPEG_SCANS];
    let jpeg = made_up_jpeg(0xC2, (8192, 8192), halved, &hundred, 1);
    assert_eq!(refused(&jpeg), "too large to show");
    assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_err());
    // 12 megapixels with as many are decoded, and the largest photo with the scans that
    // encoders make.
    let jpeg = made_up_jpeg(0xC2, (4032, 3024), halved, &hundred, 1);
    assert!(check_jpeg_scans(&jpeg, 4032, 3024).is_ok());
    let usual: &[&[u8]] = &[
        &[1, 2, 3],
        &[1],
        &[3],
        &[2],
        &[1],
        &[1],
        &[1, 2, 3],
        &[3],
        &[2],
        &[1],
    ];
    let jpeg = made_up_jpeg(0xC2, (8192, 8192), halved, usual, 1);
    assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_ok());
    assert!(jpeg_kept_bytes(&jpeg, 8192, 8192) < MAX_DECODE_ALLOC);
    // Also in a baseline one that has all components in its first scan: `jpeg-decoder`
    // goes on with those after it.
    let after = [&[1, 2, 3][..]; 11];
    let jpeg = made_up_jpeg(0xC0, (8192, 8192), FLAT, &after, 8192 * 8192 / 64 * 6 / 8);
    assert_eq!(refused(&jpeg), "too large to show");
    assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_err());
    let jpeg = made_up_jpeg(0xC0, (8192, 8192), FLAT, &after[..10], 8);
    assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_ok());
    // A second start marker, which the decoders pass over by a length that follows it. A
    // walk that does not take it for one meets a segment that hides all the scans.
    let mut hidden = made_up_jpeg(0xC2, (8192, 8192), halved, &hundred, 1);
    let first = hidden.windows(2).position(|two| two == [0xFF, 0xDA]);
    // After its marker, its header of three components and its byte of data.
    let after = first.unwrap() + 2 + 12 + 1;
    let start = [0xFF, 0xD8, 0, 6, 0xFF, 0xE0, 0xFF, 0xFF];
    hidden.splice(after..after, start);
    assert_eq!(jpeg_scan_bytes(&hidden, MAX_JPEG_SCANS), Err(()));
    assert_eq!(refused(&hidden), "too large to show");
    // An odd header hides nothing.
    let mut odd = made_up_jpeg(0xC0, (4096, 4096), FLAT, &[&[1][..]; 40], 8);
    odd.splice(2..2, [0]);
    assert!(check_jpeg_scans(&odd, 4096, 4096).is_err());
}

#[test]
fn progressive_jpeg_above_scan_limit_is_rejected_without_fallback() {
    // 272 > EMOTE_PIXELS.0 * 2 (256), so decoding routes through `decode_jpeg_scaled`.
    let within = synthetic_progressive_gray_jpeg(272, 16, MAX_JPEG_SCANS);
    // 34 by 2 blocks of a bit each.
    assert_eq!(
        jpeg_scan_bytes(&within, MAX_JPEG_SCANS),
        Ok(Some(MAX_JPEG_SCANS * 9))
    );
    let decoded = decode(&within, EMOTE_PIXELS).expect("100 scans should decode cleanly");
    assert_eq!(decoded.original, (272, 16));

    let too_many = synthetic_progressive_gray_jpeg(272, 16, MAX_JPEG_SCANS + 5);
    assert_eq!(jpeg_scan_bytes(&too_many, MAX_JPEG_SCANS), Ok(None));
    assert_eq!(
        decode(&too_many, EMOTE_PIXELS).err().as_deref(),
        Some("the file is damaged")
    );
}

#[test]
fn a_large_jpeg_without_its_pixels_is_not_made_up_block_by_block() {
    // The smallest whole one: a bit for each of the 34 by 2 blocks.
    let whole = synthetic_progressive_gray_jpeg(272, 16, 1);
    assert_eq!(jpeg_scan_bytes(&whole, MAX_JPEG_SCANS), Ok(Some(9)));
    assert!(jpeg_may_be_whole(9, 272, 16) && !jpeg_may_be_whole(8, 272, 16));
    // Cut off in the scan it has what is there, also with a stuffed byte in it.
    let cut = &whole[..whole.len() - 5];
    assert_eq!(jpeg_scan_bytes(cut, MAX_JPEG_SCANS), Ok(Some(6)));
    let mut stuffed = whole[..whole.len() - 4].to_vec();
    stuffed.extend_from_slice(&[0xFF, 0x00, 0xFF, 0xD9]);
    assert_eq!(jpeg_scan_bytes(&stuffed, MAX_JPEG_SCANS), Ok(Some(9)));

    // A photo that lost its end is shown as far as it goes, as before.
    let mut photo = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_fn(1400, 1000, |x, y| {
        image::Rgb([(x / 6) as u8, (y / 4) as u8, 90])
    }))
    .write_to(&mut Cursor::new(&mut photo), ImageFormat::Jpeg)
    .unwrap();
    let scan_bytes = jpeg_scan_bytes(&photo, MAX_JPEG_SCANS).unwrap().unwrap();
    assert!(jpeg_may_be_whole(scan_bytes, 1400, 1000));
    photo.truncate(photo.len() - scan_bytes + 1000);
    assert!(!jpeg_may_be_whole(1000, 1400, 1000));
    let decoded = decode(&photo, EMOTE_PIXELS).expect("the part that is there");
    assert_eq!(decoded.original, (1400, 1000));
}

#[test]
fn jpeg_scan_counter_skips_app_segment_payload_bytes() {
    let mut base = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(272, 16, image::Rgb([30, 90, 150])))
        .write_to(&mut Cursor::new(&mut base), ImageFormat::Jpeg)
        .unwrap();
    // Repeat 0xFF 0xDA 120 times inside an APP1 segment (payload length 240 + 2).
    let payload: Vec<u8> = [0xFFu8, 0xDA].into_iter().cycle().take(240).collect();
    let seg_len = (payload.len() + 2) as u16;
    let mut with_app1 = Vec::with_capacity(base.len() + payload.len() + 4);
    with_app1.extend_from_slice(&base[..2]);
    with_app1.extend_from_slice(&[0xFF, 0xE1]);
    with_app1.extend_from_slice(&seg_len.to_be_bytes());
    with_app1.extend_from_slice(&payload);
    with_app1.extend_from_slice(&base[2..]);

    let scan_bytes = jpeg_scan_bytes(&with_app1, MAX_JPEG_SCANS);
    assert!(matches!(scan_bytes, Ok(Some(_))));
    assert_eq!(scan_bytes, jpeg_scan_bytes(&base, MAX_JPEG_SCANS));
    let decoded = decode(&with_app1, EMOTE_PIXELS).expect("APP1 payload bytes are not SOS");
    assert_eq!(decoded.original, (272, 16));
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

#[test]
fn jpeg_with_truncated_trailing_segment_falls_through_to_image_reader() {
    let mut jpg = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(32, 32, image::Rgb([40, 120, 200])))
        .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
        .unwrap();
    // Pad 16 bytes past the last MCU's bit buffer, then place an unstuffed marker
    // with an out-of-bounds length before EOI: `jpeg_scan_bytes` returns
    // `Err(())`, so decoding skips `jpeg-decoder` and lets `ImageReader` decode it.
    let eoi = jpg.len() - 2;
    assert_eq!(jpg.get(eoi..), Some(&[0xFF, 0xD9][..]));
    let mut trailer = vec![0u8; 16];
    trailer.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF]);
    jpg.splice(eoi..eoi, trailer);
    assert_eq!(jpeg_scan_bytes(&jpg, MAX_JPEG_SCANS), Err(()));
    let decoded = decode(&jpg, THUMBNAIL_PIXELS)
        .expect("truncated trailing marker should skip jpeg-decoder and reach ImageReader");
    assert_eq!(decoded.original, (32, 32));
}
