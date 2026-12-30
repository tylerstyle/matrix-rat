use std::io::Cursor;

use image::ImageFormat;

use super::{
    BrowserImageHeader, check_browser_avatar_header, check_browser_bitmap_header, is_animated_png,
};
use crate::images::testing::gif_with_frame;
use crate::images::tests::{ANIMATED, animated_gif, crc32};
use crate::images::{DecodeLimits, demo_picture};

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
