use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};
use matrix_sdk::ruma::events::room::MediaSource;

use super::{
    BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, DecodeLimits, THUMBNAIL_PIXELS,
    browser_skip_download_reason, browser_wasm_skip_download_reason, fit_within,
};
use crate::images::tests::crc32;
use crate::images::{decode_with_limits, demo_picture};
use crate::model::{ImageInfo, ImageSource, MediaRef};
use crate::platform::Platform;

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
    // right after SOI (`0xFF, 0xD8`).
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

#[test]
fn fit_within_preserves_aspect_ratio_without_upscaling() {
    assert_eq!(fit_within((80, 60), (160, 120)), (80, 60));
    assert_eq!(fit_within((400, 200), (160, 120)), (160, 80));
    assert_eq!(fit_within((200, 400), (160, 120)), (60, 120));
    assert_eq!(fit_within((3024, 4032), (160, 120)), (90, 120));
    assert_eq!(fit_within((10_000, 1), (160, 120)), (160, 1));
    assert_eq!(fit_within((1, 10_000), (160, 120)), (1, 120));
}
