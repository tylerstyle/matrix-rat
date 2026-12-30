use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};

use super::{
    MAX_JPEG_SCANS, check_jpeg_scans, jpeg_kept_bytes, jpeg_may_be_whole, jpeg_scan_bytes,
};
use crate::images::testing::made_up_jpeg;
use crate::images::{
    DecodeLimits, EMOTE_PIXELS, FULL_PIXELS, MAX_DECODE_ALLOC, THUMBNAIL_PIXELS, decode,
    decode_with_limits,
};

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
