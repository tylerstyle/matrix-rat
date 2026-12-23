//! Small pictures made here, with all that a camera, an editor or a phone puts into them,
//! and what is left of that.

use image::codecs::gif::{GifEncoder, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{PngDecoder, PngEncoder};
use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::metadata::Orientation;
use image::{AnimationDecoder, Delay, Frame, ImageEncoder, RgbaImage};

use super::*;

/// Part of everything that must not go out with a picture: the place, a comment, a
/// thumbnail, an app's own notes, what follows the end of the image.
const SECRET: &[u8] = b"SECRET";
/// A colour profile, as far as anything here looks at one.
const PROFILE: &[u8] = b"a profile of the colours, of an odd length";
const ALL: [ImageFormat; 5] = [
    ImageFormat::Jpeg,
    ImageFormat::Png,
    ImageFormat::WebP,
    ImageFormat::Gif,
    ImageFormat::Bmp,
];

/// Whether anything that must not go out is in `bytes`, or the marks of the blocks that
/// hold such things.
pub(crate) fn tells(bytes: &[u8]) -> bool {
    let marks: [&[u8]; 9] = [
        SECRET,
        b"xmpmeta",
        b"GPS",
        b"MPF\0",
        b"Photoshop",
        b"JFXX",
        b"tEXt",
        b"XMP ",
        b"ftyp",
    ];
    marks.iter().any(|mark| holds(bytes, mark))
}

fn holds(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|part| part == what)
}

fn pixels(seed: u8) -> RgbaImage {
    RgbaImage::from_fn(40, 24, |x, y| {
        let (x, y) = (x as u8 * 6, y as u8 * 10);
        image::Rgba([x ^ seed, y, x.wrapping_add(y), 255])
    })
}

/// An Exif block, from the TIFF header on, as a camera writes one: what the camera is, how
/// the picture is turned, and where it was taken; then a small version of the picture.
fn camera(orientation: u16, big_endian: bool) -> Vec<u8> {
    let short = |n: u16| {
        if big_endian {
            n.to_be_bytes()
        } else {
            n.to_le_bytes()
        }
    };
    let long = |n: u32| {
        if big_endian {
            n.to_be_bytes()
        } else {
            n.to_le_bytes()
        }
    };
    let make = b"SECRET camera\0";
    let place = b"SECRET GPS 52.5163,13.3777\0";
    let mut tiff = if big_endian { *b"MM\0*" } else { *b"II*\0" }.to_vec();
    tiff.extend(long(8));
    tiff.extend(short(3));
    let data = 8 + 2 + 3 * 12 + 4;
    // Who made it (text), the orientation (one short), the place's directory.
    for (tag, kind, count, value) in [
        (0x010F, 2, make.len() as u32, long(data)),
        (0x0112, 3, 1, {
            let [a, b] = short(orientation);
            [a, b, 0, 0]
        }),
        (0x8825, 4, 1, long(data + make.len() as u32)),
    ] {
        tiff.extend(short(tag));
        tiff.extend(short(kind));
        tiff.extend(long(count));
        tiff.extend(value);
    }
    tiff.extend(long(0));
    tiff.extend(make);
    tiff.extend(place);
    tiff.extend(b"SECRET thumbnail");
    tiff
}

// ----- JPEG ------------------------------------------------------------------------------

fn segment(marker: u8, body: &[&[u8]]) -> Vec<u8> {
    let body = body.concat();
    let mut segment = vec![0xFF, marker];
    segment.extend((body.len() as u16 + 2).to_be_bytes());
    segment.extend(body);
    segment
}

/// The encoder's picture without its own header: its tables, its frame, its scan, its end.
fn jpeg_body() -> Vec<u8> {
    let mut bytes = Vec::new();
    let rgb = image::DynamicImage::from(pixels(0)).to_rgb8();
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 90))
        .unwrap();
    assert_eq!(bytes[..4], [0xFF, 0xD8, 0xFF, 0xE0]);
    bytes.split_off(4 + usize::from(bytes[5]))
}

/// A photo of a phone that is turned as `orientation` says, with everything in it that
/// such photos have.
fn photo(orientation: u16) -> Vec<u8> {
    let xmp = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>SECRET</x:xmpmeta>";
    let mut bytes = vec![0xFF, 0xD8];
    // A thumbnail of 2 x 2 pixels, three bytes each.
    bytes.extend(segment(
        0xE0,
        &[b"JFIF\0\x01\x02\x01\0\x48\0\x48\x02\x02", b"SECRETSECRET"],
    ));
    bytes.extend(segment(0xE0, &[b"JFXX\0\x10", b"SECRET thumbnail"]));
    bytes.extend(segment(0xE1, &[b"Exif\0\0", &camera(orientation, true)]));
    bytes.extend(segment(0xE1, &[xmp]));
    bytes.extend(segment(
        0xE1,
        &[
            b"http://ns.adobe.com/xmp/extension/\0",
            // Which XMP it goes on, how long that is, and where this part belongs.
            &[b'A'; 32],
            &[0, 0, 0, 11, 0, 0, 0, 0],
            b"SECRET more",
        ],
    ));
    // Two things in the same kind of segment: the further pictures, and the profile.
    bytes.extend(segment(0xE2, &[b"MPF\0", b"II*\0SECRET depth map"]));
    bytes.extend(segment(0xE2, &[b"FPXR\0", b"SECRET"]));
    let (one, two) = PROFILE.split_at(20);
    bytes.extend(segment(0xE2, &[b"ICC_PROFILE\0\x01\x02", one]));
    bytes.extend(segment(0xE2, &[b"ICC_PROFILE\0\x02\x02", two]));
    bytes.extend(segment(0xED, &[b"Photoshop 3.0\0", b"SECRET caption"]));
    // The colours are stored as brightness and two differences: 1, its last byte.
    bytes.extend(segment(0xEE, &[b"Adobe\0\x64\0\0\0\0\x01", b"SECRET"]));
    bytes.extend(segment(0xEE, &[b"Other\0", b"SECRET"]));
    bytes.extend(segment(0xEF, &[b"SECRET"]));
    bytes.extend(segment(0xFE, &[b"SECRET comment"]));
    // Markers may have more than one 0xFF.
    bytes.extend([0xFF, 0xFF]);
    bytes.extend(jpeg_body());
    // A motion photo: a whole video follows, which has the place too.
    bytes.extend(b"\0\0\0\x18ftypmp42 SECRET \xFF\xD9 \xFF\xD8\xFF");
    bytes
}

/// The segments of a JPEG up to its first scan: their markers and bodies.
fn segments(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut all = Vec::new();
    let mut at = 2;
    loop {
        assert_eq!(bytes[at], 0xFF);
        let marker = bytes[at + 1];
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        all.push((marker, bytes[at + 4..at + 2 + length].to_vec()));
        if marker == 0xDA {
            return all;
        }
        at += 2 + length;
    }
}

/// Of the segments an app may put its own into, only those with these beginnings stay
/// (the reviewer's first trap): the same kinds hold previews and further pictures.
#[test]
fn a_jpeg_keeps_only_its_header_its_profile_and_adobes_segment() {
    let clean = cleaned(&photo(6));
    let kept: Vec<(u8, Vec<u8>)> = segments(&clean)
        .into_iter()
        .filter(|(marker, _)| (0xE0..=0xEF).contains(marker) || *marker == 0xFE)
        .collect();
    let (one, two) = PROFILE.split_at(20);
    let exif = [&b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0"[..]];
    assert_eq!(
        kept,
        [
            // Without its thumbnail: 0 x 0 pixels.
            (0xE0, b"JFIF\0\x01\x02\x01\0\x48\0\x48\0\0".to_vec()),
            (0xE1, exif.concat()),
            (0xE2, [b"ICC_PROFILE\0\x01\x02", one].concat()),
            (0xE2, [b"ICC_PROFILE\0\x02\x02", two].concat()),
            (0xEE, b"Adobe\0\x64\0\0\0\0\x01".to_vec()),
        ]
    );
    // And it ends where the image does.
    assert!(clean.ends_with(&jpeg_body()[jpeg_body().len() - 40..]));
}

/// A part of a profile that cannot be one (the third of two, one without a number) is
/// something else.
#[test]
fn a_part_of_no_profile_goes() {
    let mut bytes = vec![0xFF, 0xD8];
    for part in [
        &b"\x03\x02SECRET"[..],
        b"\0\x02SECRET",
        b"\0\0SECRET",
        b"\x01",
    ] {
        bytes.extend(segment(0xE2, &[b"ICC_PROFILE\0", part]));
    }
    bytes.extend(jpeg_body());
    assert_eq!(cleaned(&bytes), [&[0xFF, 0xD8][..], &jpeg_body()].concat());
}

/// The app's decoders go by the last Exif block that says how a picture is turned.
#[test]
fn of_several_exif_blocks_the_last_that_turns_the_picture_counts() {
    let mut bytes = vec![0xFF, 0xD8];
    bytes.extend(segment(0xE1, &[b"Exif\0\0", &camera(3, false)]));
    bytes.extend(segment(0xE1, &[b"Exif\0\0", &camera(8, true)]));
    bytes.extend(segment(0xE1, &[b"Exif\0\0", b"II*\0 no directory"]));
    bytes.extend(jpeg_body());
    let clean = cleaned(&bytes);
    assert_eq!(turn(&clean, ImageFormat::Jpeg), Orientation::Rotate270);
    let blocks = segments(&clean);
    assert_eq!(blocks.iter().filter(|(kind, _)| *kind == 0xE1).count(), 1);
    assert_eq!(blocks[0].0, 0xE1, "where the first one was");
}

/// A smallest Exif block is smaller than the new one, by the four bytes that some leave
/// out at its end.
#[test]
fn the_new_exif_block_may_be_longer_than_the_one_it_replaces() {
    let tiff = &b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x05\0\0"[..];
    let mut bytes = vec![0xFF, 0xD8];
    bytes.extend(segment(0xE1, &[b"Exif\0\0", tiff]));
    bytes.extend(jpeg_body());
    let clean = clean("a.jpg", None, bytes.clone()).unwrap();
    assert_eq!(clean.len(), bytes.len() + 4);
    assert_eq!(turn(&clean, ImageFormat::Jpeg), Orientation::Rotate90FlipH);
}

/// A scan's data runs to its next marker: restart markers and escaped 0xFF bytes are its
/// own. Between scans stand tables; an app's segments there go. (Progressive photos have
/// several scans; the encoder at hand makes none.)
#[test]
fn a_jpeg_of_several_scans_keeps_all_of_their_data() {
    let frame = segment(0xC2, &[&[8, 0, 24, 0, 40, 1, 1, 0x11, 0]]);
    let scan = segment(0xDA, &[&[1, 1, 0, 0, 0, 0]]);
    let data = [
        1, 2, 0xFF, 0x00, 3, 0xFF, 0xD0, 4, 0xFF, 0xFF, 0x00, 5, 0xFF, 0xD7, 6,
    ];
    let table = segment(0xC4, &[&[0; 17], &[1; 33]]);
    let head = [0xFF, 0xD8];
    let restart = segment(0xDD, &[&[0, 2]]);
    let lines = segment(0xDC, &[&[0, 24]]);
    let bytes = [
        &head[..],
        &restart,
        &frame,
        &scan,
        &data,
        &segment(0xE1, &[b"Exif\0\0", &camera(6, true)]),
        &segment(0xE2, &[b"ICC_PROFILE\0\x01\x01", b"SECRET"]),
        &segment(0xFE, &[b"SECRET"]),
        &lines,
        &table,
        &scan,
        &data,
        &[0xFF, 0xFF, 0xD9],
        b"SECRET",
    ]
    .concat();
    let expected = [
        &head[..],
        &restart,
        &frame,
        &scan,
        &data,
        &lines,
        &table,
        &scan,
        &data,
        &[0xFF, 0xD9],
    ]
    .concat();
    assert_eq!(clean("a.jpg", None, bytes), Ok(expected));
}

#[test]
fn a_damaged_jpeg_is_refused() {
    let body = jpeg_body();
    let start = &[0xFF, 0xD8][..];
    let frame = segment(0xC0, &[&[8, 0, 24, 0, 40, 1, 1, 0x11, 0]]);
    let scan = [&segment(0xDA, &[&[1, 1, 0, 0, 63, 0]])[..], &[1, 2, 3]].concat();
    let end = &[0xFF, 0xD9][..];
    let refused: &[(&str, Vec<u8>)] = &[
        (
            "bytes between segments",
            [start, &frame, b"SECRET", &scan, end].concat(),
        ),
        ("a second start", [start, start, &body].concat()),
        ("a restart marker", [start, &[0xFF, 0xD0], &body].concat()),
        (
            "a marker of nothing",
            [start, &[0xFF, 0x02, 0, 2], &body].concat(),
        ),
        (
            "a length of 1",
            [start, &[0xFF, 0xFE, 0, 1], &body].concat(),
        ),
        ("a length past the end", {
            [start, &frame, &[0xFF, 0xFE, 0xFF, 0xFF], &scan, end].concat()
        }),
        ("something behind a table", {
            let table = segment(0xDB, &[&[0; 65], b"SECRET"]);
            [start, &table, &body].concat()
        }),
        ("something behind a Huffman table", {
            let table = segment(0xC4, &[&[0; 17], b"SECRET"]);
            [start, &table, &body].concat()
        }),
        ("something behind the restart interval", {
            [start, &segment(0xDD, &[b"\0\x01SECRET"]), &body].concat()
        }),
        ("something behind the frame", {
            let frame = segment(0xC0, &[&[8, 0, 24, 0, 40, 1, 1, 0x11, 0], b"SECRET"]);
            [start, &frame, &scan, end].concat()
        }),
        ("two frames", [start, &frame, &frame, &scan, end].concat()),
        ("no frame", [start, &scan, end].concat()),
        ("no scan", [start, &frame, end].concat()),
        ("no end", [start, &frame, &scan].concat()),
        ("no size", {
            let frame = segment(0xC0, &[&[8, 0, 24]]);
            [start, &frame, &scan, end].concat()
        }),
        ("nothing", [start, &[0xFF]].concat()),
    ];
    assert!(clean("a.jpg", None, [start, &frame, &scan, end].concat()).is_ok());
    for (what, bytes) in refused {
        assert_refused(what, bytes);
    }
}

// ----- PNG -------------------------------------------------------------------------------

fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(body);
    let sum = crc32(&chunk[4..]);
    chunk.extend(sum.to_be_bytes());
    chunk
}

/// The checksum bit by bit, apart from the table the module works with.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |mut crc, byte| {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
        crc
    })
}

/// The chunks of a PNG: their kinds and bodies, their checksums looked at.
fn chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut all = Vec::new();
    let mut at = 8;
    while at < bytes.len() {
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind = bytes[at + 4..at + 8].try_into().unwrap();
        let body = bytes[at + 8..at + 8 + length].to_vec();
        assert_eq!(chunk(&kind, &body), bytes[at..at + 12 + length], "{kind:?}");
        all.push((kind, body));
        at += 12 + length;
    }
    all
}

fn png_of(image: &RgbaImage, profile: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = PngEncoder::new(&mut bytes);
    if profile {
        encoder.set_icc_profile(PROFILE.to_vec()).unwrap();
    }
    image.write_with_encoder(encoder).unwrap();
    bytes
}

/// A screenshot an editor has been at, with `after` right behind its header.
fn screenshot(after: &[Vec<u8>]) -> Vec<u8> {
    let bytes = png_of(&pixels(0), true);
    let end = bytes.len() - 12;
    [
        &bytes[..33],
        &after.concat(),
        &chunk(b"tEXt", b"Software\0SECRET editor"),
        &chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta>SECRET"),
        &chunk(b"tIME", b"\x07\xea\x0c\x17SEC"),
        &chunk(b"iDOT", b"SECRET"),
        &bytes[33..end],
        &chunk(b"zTXt", b"Comment\0\0SECRET"),
        &chunk(b"eXIf", &camera(3, false)),
        &bytes[end..],
        // What an editor left of the longer file it wrote over.
        b"IDAT SECRET",
        &bytes[end..],
    ]
    .concat()
}

fn snapshot(orientation: u16) -> Vec<u8> {
    screenshot(&[
        chunk(b"pHYs", &[0, 0, 0x0B, 0x13, 0, 0, 0x0B, 0x13, 1]),
        chunk(b"eXIf", &camera(orientation, true)),
    ])
}

/// The colours of a wide-gamut or HDR picture are lost without these (the reviewer's third
/// trap).
#[test]
fn a_png_keeps_every_chunk_about_its_colours() {
    let bytes = png_of(&pixels(0), false);
    let colors = [
        chunk(b"cICP", &[9, 16, 0, 1]),
        chunk(b"mDCV", &[1; 24]),
        chunk(b"cLLI", &[2; 8]),
        chunk(b"mDCv", &[1; 24]),
        chunk(b"cLLi", &[2; 8]),
        chunk(b"cHRM", &[3; 32]),
        chunk(b"gAMA", &[0, 0, 0xB1, 0x8F]),
        chunk(b"sBIT", &[8; 4]),
        chunk(b"sRGB", &[0]),
        chunk(b"bKGD", &[0; 6]),
        chunk(b"tRNS", &[0; 6]),
    ]
    .concat();
    let with = |more: &[u8]| [&bytes[..33], &colors, more, &bytes[33..]].concat();
    let walked = |bytes: Vec<u8>| {
        let mut file = Walk::new(Bytes::Taken(bytes));
        let new = png::walk(&mut file).unwrap();
        file.finish(new)
    };
    // (Walked only: a decoder may not take all of them together.)
    assert_eq!(walked(with(&chunk(b"tEXt", b"a\0SECRET"))), with(&[]));
    let clean = cleaned(&snapshot(1));
    let kinds: Vec<[u8; 4]> = chunks(&clean).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds[..3], [*b"IHDR", *b"pHYs", *b"iCCP"]);
    assert!(kinds[3..kinds.len() - 1].iter().all(|kind| kind == b"IDAT"));
    assert_eq!(kinds.last(), Some(b"IEND"));
}

/// In a PNG the block has no `Exif\0\0` in front, and a checksum behind (the reviewer's
/// second trap).
#[test]
fn a_turned_png_gets_a_new_exif_chunk_with_the_orientation_alone() {
    let expected = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x08\0\0\0\0\0\0\0";
    let clean = cleaned(&snapshot(8));
    let exif: Vec<Vec<u8>> = chunks(&clean)
        .into_iter()
        .filter(|(kind, _)| kind == b"eXIf")
        .map(|(_, body)| body)
        .collect();
    assert_eq!(exif, [expected.to_vec()]);
    assert_eq!(turn(&clean, ImageFormat::Png), Orientation::Rotate270);
    // One whose checksum is wrong is none to a decoder, and none here.
    let mut wrong = chunk(b"eXIf", &camera(6, true));
    *wrong.last_mut().unwrap() ^= 1;
    let bytes = png_of(&pixels(0), false);
    let bytes = [&bytes[..33], &wrong, &bytes[33..]].concat();
    let mut file = Walk::new(Bytes::Taken(bytes));
    assert!(png::walk(&mut file).unwrap().is_none());
}

#[test]
fn an_animated_png_keeps_its_animation() {
    let (one, two) = (png_of(&pixels(0), false), png_of(&pixels(90), false));
    let data = |bytes: &[u8]| -> Vec<u8> {
        let parts = chunks(bytes).into_iter();
        parts
            .filter(|(kind, _)| kind == b"IDAT")
            .flat_map(|(_, body)| body)
            .collect()
    };
    let control = |number: u8| {
        let mut body = vec![0, 0, 0, number, 0, 0, 0, 40, 0, 0, 0, 24];
        body.extend([0; 8]);
        body.extend([0, 1, 0, 10, 0, 0]);
        chunk(b"fcTL", &body)
    };
    let end = one.len() - 12;
    let bytes = [
        &one[..33],
        &chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]),
        &control(0),
        &chunk(b"IDAT", &data(&one)),
        &chunk(b"tEXt", b"a\0SECRET"),
        &control(1),
        &chunk(b"fdAT", &[&[0, 0, 0, 2][..], &data(&two)].concat()),
        &one[end..],
    ]
    .concat();
    let clean = cleaned(&bytes);
    let frames = |bytes: &[u8]| {
        let decoder = PngDecoder::new(Cursor::new(bytes)).unwrap();
        assert!(decoder.is_apng().unwrap());
        shown(decoder.apng().unwrap().into_frames())
    };
    assert_eq!(frames(&bytes).len(), 2);
    assert_eq!(frames(&bytes), frames(&clean));
}

#[test]
fn a_damaged_png_is_refused() {
    let bytes = png_of(&pixels(0), false);
    let end = bytes.len() - 12;
    let with = |more: &[u8]| [&bytes[..33], more, &bytes[33..]].concat();
    let refused: &[(&str, Vec<u8>)] = &[
        ("no end", bytes[..end].to_vec()),
        ("an end cut short", bytes[..bytes.len() - 1].to_vec()),
        (
            "an end whose checksum is something else",
            [&bytes[..bytes.len() - 4], b"told"].concat(),
        ),
        ("no data", [&bytes[..33], &bytes[end..]].concat()),
        ("no header", [&bytes[..8], &bytes[33..]].concat()),
        ("two headers", with(&bytes[8..33])),
        (
            "a chunk that must be known",
            with(&chunk(b"CgBI", b"SECRET")),
        ),
        ("a kind that is no name", with(&chunk(b"a\0bC", b"SECRET"))),
        ("a length past the end", with(b"\x7f\xff\xff\xfftEXt")),
        ("a length past any", with(b"\xff\xff\xff\xfftEXt")),
        (
            "a chunk that is too long",
            with(&chunk(b"gAMA", b"\0\0\xb1\x8fSECRET")),
        ),
        ("a palette of no colours", with(&chunk(b"PLTE", b"SECRET!"))),
    ];
    assert!(clean("a.png", None, with(&chunk(b"abCd", b"SECRET"))).is_ok());
    for (what, bytes) in refused {
        assert_refused(what, bytes);
    }
}

// ----- WebP ------------------------------------------------------------------------------

fn riff_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut chunk = kind.to_vec();
    chunk.extend((body.len() as u32).to_le_bytes());
    chunk.extend(body);
    // Not a zero: nobody looks at it, so it could tell something.
    chunk.extend(vec![b'!'; body.len() % 2]);
    chunk
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let chunks = chunks.concat();
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((chunks.len() as u32 + 4).to_le_bytes());
    bytes.extend(b"WEBP");
    bytes.extend(chunks);
    bytes
}

/// The chunks of a WebP file (or of an animation's frame): their kinds and bodies.
fn riff_chunks(mut bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut all = Vec::new();
    while !bytes.is_empty() {
        let length = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let body = bytes[8..8 + length].to_vec();
        all.push((bytes[..4].try_into().unwrap(), body));
        if length % 2 == 1 {
            assert_eq!(bytes[8 + length], 0);
        }
        bytes = &bytes[8 + length + length % 2..];
    }
    all
}

/// The chunks of a whole WebP file, whose own length is right.
fn webp_chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let length = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(length + 8, bytes.len());
    riff_chunks(&bytes[12..])
}

/// The picture's own chunk (`VP8L`) of a WebP file without anything else.
fn vp8l(seed: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let encoder = WebPEncoder::new_lossless(&mut bytes);
    pixels(seed).write_with_encoder(encoder).unwrap();
    let mut chunks = webp_chunks(&bytes);
    assert_eq!(chunks.len(), 1);
    let (kind, body) = chunks.remove(0);
    riff_chunk(&kind, &body)
}

fn vp8x(flags: u8) -> Vec<u8> {
    riff_chunk(b"VP8X", &[flags, 0, 0, 0, 39, 0, 0, 23, 0, 0])
}

/// A WebP file with everything it can have, its Exif block as `exif`.
fn webp_with(exif: &[u8]) -> Vec<u8> {
    let mut bytes = riff(&[
        vp8x(HAS_ALL),
        riff_chunk(b"ICCP", PROFILE),
        riff_chunk(b"abcd", b"SECRET chunk"),
        vp8l(0),
        riff_chunk(b"EXIF", exif),
        riff_chunk(b"XMP ", b"<x:xmpmeta>SECRET</x:xmpmeta>"),
        riff_chunk(b"EXIF", &camera(3, true)),
    ]);
    bytes.extend(b"SECRET tail");
    bytes
}

/// A colour profile, transparency, Exif and XMP.
const HAS_ALL: u8 = 0x20 | 0x10 | 0x08 | 0x04;

/// The reviewer's second trap: the block is plain TIFF in WebP (some writers put the JPEG's
/// `Exif\0\0` in front: read, not written), the flags and the file's length follow what is
/// in it, and an odd chunk has a zero behind it.
#[test]
fn a_webp_says_what_is_left_in_it() {
    let expected = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let prefixed = [&b"Exif\0\0"[..], &camera(6, true)].concat();
    for exif in [camera(6, true), camera(6, false), prefixed] {
        let clean = cleaned(&webp_with(&exif));
        let chunks = webp_chunks(&clean);
        let kinds: Vec<[u8; 4]> = chunks.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [*b"VP8X", *b"ICCP", *b"VP8L", *b"EXIF"]);
        assert_eq!(chunks[0].1[0], 0x20 | 0x10 | 0x08);
        assert_eq!(chunks[1].1, PROFILE);
        assert_eq!(chunks[3].1, expected);
        assert_eq!(turn(&clean, ImageFormat::WebP), Orientation::Rotate90);
    }
    // One that stands upright has no such block, and does not say it had.
    let clean = cleaned(&webp_with(&camera(1, true)));
    let chunks = webp_chunks(&clean);
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].1[..4], [0x20 | 0x10, 0, 0, 0]);
}

/// Without `VP8X` a file is its one chunk: whatever else is in it, no app looks at.
#[test]
fn a_simple_webp_keeps_its_picture_alone() {
    let bytes = riff(&[
        vp8l(0),
        riff_chunk(b"EXIF", &camera(6, true)),
        riff_chunk(b"XMP ", b"SECRET"),
    ]);
    let clean = cleaned(&bytes);
    let kinds: Vec<[u8; 4]> = webp_chunks(&clean).iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [*b"VP8L"]);
}

#[test]
fn an_animated_webp_keeps_its_animation() {
    let frame = |seed: u8, more: &[u8]| {
        // At 0, 0; 40 x 24 pixels, each less one; 100 ms.
        let mut body = vec![0, 0, 0, 0, 0, 0, 39, 0, 0, 23, 0, 0, 100, 0, 0, 0];
        body.extend(vp8l(seed));
        body.extend(more);
        riff_chunk(b"ANMF", &body)
    };
    let secret = riff_chunk(b"note", b"SECRET!");
    let bytes = riff(&[
        vp8x(0x10 | 0x08 | 0x02),
        riff_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]),
        frame(0, &secret),
        frame(90, &[]),
        secret,
        riff_chunk(b"EXIF", &camera(1, true)),
    ]);
    let clean = cleaned(&bytes);
    let kinds: Vec<[u8; 4]> = webp_chunks(&clean).iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [*b"VP8X", *b"ANIM", *b"ANMF", *b"ANMF"]);
    for (_, body) in &webp_chunks(&clean)[2..] {
        let kinds: Vec<[u8; 4]> = riff_chunks(&body[16..])
            .iter()
            .map(|(kind, _)| *kind)
            .collect();
        assert_eq!(kinds, [*b"VP8L"]);
    }
    let frames = |bytes: &[u8]| {
        let decoder = WebPDecoder::new(Cursor::new(bytes)).unwrap();
        assert!(decoder.has_animation());
        shown(decoder.into_frames())
    };
    assert_eq!(frames(&bytes).len(), 2);
    assert_eq!(frames(&bytes), frames(&clean));
}

#[test]
fn a_damaged_webp_is_refused() {
    let image = vp8l(0);
    let whole = riff(&[vp8x(0x10), image.clone()]);
    let long = |by: u32| {
        let mut bytes = whole.clone();
        let length = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        bytes[4..8].copy_from_slice(&length.wrapping_add(by).to_le_bytes());
        bytes
    };
    let refused: &[(&str, Vec<u8>)] = &[
        ("longer than it is", long(1)),
        ("of any length", long(u32::MAX - 100_000)),
        ("shorter than its chunk", long(u32::MAX - 1)),
        (
            "two pictures",
            riff(&[vp8x(0x10), image.clone(), image.clone()]),
        ),
        (
            "no picture",
            riff(&[vp8x(0x10), riff_chunk(b"ICCP", PROFILE)]),
        ),
        ("nothing", riff(&[])),
        ("a chunk past the end", {
            riff(&[vp8x(0x10), image.clone(), b"abcd\xff\xff\xff\xff".to_vec()])
        }),
        (
            "a chunk of three bytes",
            riff(&[vp8x(0x10), image.clone(), b"abc".to_vec()]),
        ),
        ("a header that is too long", {
            riff(&[
                riff_chunk(b"VP8X", b"\x10\0\0\0\x27\0\0\x17\0\0SECRET"),
                image.clone(),
            ])
        }),
        ("a frame without a picture", {
            let frame = riff_chunk(b"ANMF", &[0; 16]);
            let start = riff_chunk(b"ANIM", &[0; 6]);
            riff(&[vp8x(0x02), start, frame])
        }),
        ("a frame longer than its chunks", {
            let frame = riff_chunk(b"ANMF", &[&[0; 16][..], &image, b"SECRET"].concat());
            let start = riff_chunk(b"ANIM", &[0; 6]);
            riff(&[vp8x(0x02), start, frame])
        }),
    ];
    assert!(clean("a.webp", None, whole.clone()).is_ok());
    for (what, bytes) in refused {
        assert_refused(what, bytes);
    }
}

// ----- GIF -------------------------------------------------------------------------------

/// An extension: its label, then its data in pieces.
fn extension(label: u8, pieces: &[&[u8]]) -> Vec<u8> {
    let mut block = vec![0x21, label];
    for piece in pieces {
        block.push(piece.len() as u8);
        block.extend(*piece);
    }
    block.push(0);
    block
}

/// Where the blocks of a GIF begin, and where each ends (as [`gif::walk`] finds them).
fn gif_blocks(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let table = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            6 << (flags & 7)
        }
    };
    let mut at = 13 + table(bytes[10]);
    let mut all = Vec::new();
    loop {
        let start = at;
        let kind = match bytes[at] {
            0x3B => {
                assert_eq!(at + 1, bytes.len());
                return all;
            }
            0x2C => {
                at += 11 + table(bytes[at + 9]);
                0x2C
            }
            _ => {
                at += 2;
                bytes[at - 1]
            }
        };
        while bytes[at] != 0 {
            at += 1 + usize::from(bytes[at]);
        }
        at += 1;
        all.push((kind, bytes[start..at].to_vec()));
    }
}

/// An animation of two images as the encoder makes it, taken apart: its header, and its
/// blocks.
fn gif_parts() -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut bytes = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut bytes);
        encoder.set_repeat(Repeat::Finite(7)).unwrap();
        let delay = Delay::from_numer_denom_ms(120, 1);
        for seed in [0, 90] {
            let frame = Frame::from_parts(pixels(seed), 0, 0, delay);
            encoder.encode_frame(frame).unwrap();
        }
    }
    let blocks = gif_blocks(&bytes);
    let kinds: Vec<u8> = blocks.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [0xFF, 0xF9, 0x2C, 0xF9, 0x2C]);
    let length: usize = blocks.iter().map(|(_, block)| block.len()).sum();
    let header = bytes[..bytes.len() - 1 - length].to_vec();
    (header, blocks.into_iter().map(|(_, block)| block).collect())
}

fn animation() -> Vec<u8> {
    let (header, blocks) = gif_parts();
    // XMP does not come in pieces: its text, then bytes that lead any reader to the end.
    let mut xmp = b"\x21\xFF\x0BXMP DataXMP<x:xmpmeta>SECRET</x:xmpmeta>".to_vec();
    xmp.push(1);
    xmp.extend((0..=255).rev());
    xmp.push(0);
    let text = b"\0\0\0\0\x08\0\x08\0\x08\x08\x01\0";
    [
        header,
        extension(0xFE, &[b"SECRET comment", b"SECRET more"]),
        // The count, with more put into the same block.
        extension(
            0xFF,
            &[
                b"NETSCAPE2.0",
                b"\x02\0\0\0\0SECRET",
                b"\x01\x07\0",
                b"SECRET",
            ],
        ),
        extension(0xFF, &[b"NETSCAPE2.0", b"\x01\x08\0"]),
        extension(0xFF, &[b"SECRETAPP10", b"\x01\x07\0"]),
        extension(0xFF, &[b"SECRET", b"\x01\x07\0"]),
        xmp,
        blocks[1].clone(),
        extension(0xFE, &[b"SECRET between a control block and its image"]),
        blocks[2].clone(),
        // A text, shown as its control block says.
        extension(0xF9, &[&[4, 50, 0, 0]]),
        extension(0x01, &[text, b"SECRET text"]),
        extension(0x42, &[b"SECRET, whatever it is"]),
        blocks[3].clone(),
        blocks[4].clone(),
        b";SECRET tail;".to_vec(),
    ]
    .concat()
}

/// The reviewer's fourth trap: of an application's extension only the piece that says how
/// often the animation is played.
#[test]
fn a_gif_keeps_its_images_and_how_often_it_is_played() {
    let (header, blocks) = gif_parts();
    let expected = [
        header,
        extension(0xFF, &[b"NETSCAPE2.0", b"\x01\x07\0"]),
        blocks[1].clone(),
        blocks[2].clone(),
        blocks[3].clone(),
        blocks[4].clone(),
        b";".to_vec(),
    ]
    .concat();
    assert_eq!(cleaned(&animation()), expected);
}

#[test]
fn a_damaged_gif_is_refused() {
    let (header, blocks) = gif_parts();
    let refused: &[(&str, Vec<u8>)] = &[
        ("no end", [&header[..], &blocks[1], &blocks[2]].concat()),
        ("no image", [&header[..], b";"].concat()),
        (
            "something between blocks",
            [&header[..], b"SECRET", &blocks[2], b";"].concat(),
        ),
        ("a control block of five bytes", {
            let control = extension(0xF9, &[&[0; 5]]);
            [&header[..], &control, &blocks[2], b";"].concat()
        }),
        ("a control block in two pieces", {
            let control = extension(0xF9, &[&[0; 2], &[0]]);
            [&header[..], &control, &blocks[2], b";"].concat()
        }),
        (
            "a comment without an end",
            [&header[..], b"\x21\xFE\x06SECRET"].concat(),
        ),
        (
            "an image cut short",
            [&header[..], &blocks[2][..200]].concat(),
        ),
        ("a table cut short", header[..header.len() - 1].to_vec()),
    ];
    assert!(clean("a.gif", None, [&header[..], &blocks[2], b";"].concat()).is_ok());
    for (what, bytes) in refused {
        assert_refused(what, bytes);
    }
}

// ----- BMP -------------------------------------------------------------------------------

fn bitmap() -> Vec<u8> {
    let mut bytes = Vec::new();
    let rgb = image::DynamicImage::from(pixels(0)).to_rgb8();
    rgb.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Bmp)
        .unwrap();
    bytes
}

/// A picture of 2 x 2 pixels with the newest header, whose colours are `kind`'s, and with
/// `after` behind the pixels: a profile of `profile` bytes at once.
fn newest_bitmap(kind: &[u8; 4], profile: usize, after: &[u8]) -> Vec<u8> {
    let mut header = vec![0; 124];
    header[0] = 124;
    header[4] = 2;
    header[8] = 2;
    header[12] = 1;
    header[14] = 24;
    header[56..60].copy_from_slice(kind);
    header[112] = 124 + 16;
    header[116] = profile as u8;
    let pixels = [7; 16];
    let length = (14 + 124 + 16 + after.len()) as u32;
    let mut bytes = b"BM".to_vec();
    bytes.extend(length.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend((14_u32 + 124).to_le_bytes());
    bytes.extend(header);
    bytes.extend(pixels);
    bytes.extend(after);
    bytes
}

#[test]
fn a_bmp_ends_where_its_pixels_or_its_profile_do() {
    let plain = bitmap();
    let same = |bytes: &[u8]| clean("a", None, bytes.to_vec()) == Ok(bytes.to_vec());
    assert!(same(&plain));
    let mut longer = plain.clone();
    longer.extend(b"SECRET");
    let length = longer.len() as u32;
    longer[2..6].copy_from_slice(&length.to_le_bytes());
    // Four bytes for whoever wrote the file.
    longer[6..10].copy_from_slice(b"TELL");
    assert_eq!(cleaned(&longer), plain);

    let sound = newest_bitmap(b"DEBM", PROFILE.len(), PROFILE);
    assert!(same(&sound));
    let more = newest_bitmap(b"DEBM", PROFILE.len(), &[PROFILE, b"SECRET"].concat());
    assert_eq!(cleaned(&more), sound);
    // Of usual colours: what is behind the pixels is no profile.
    let usual = newest_bitmap(b"BGRs", 0, b"SECRET");
    assert_eq!(cleaned(&usual), newest_bitmap(b"BGRs", 0, &[]));
}

#[test]
fn a_bmp_that_could_hide_something_is_refused() {
    let plain = bitmap();
    let changed = |at: usize, new: &[u8]| {
        let mut bytes = plain.clone();
        bytes[at..at + new.len()].copy_from_slice(new);
        bytes
    };
    let pixels = u32::from_le_bytes(plain[10..14].try_into().unwrap());
    let refused: &[(&str, Vec<u8>)] = &[
        ("cut short", plain[..plain.len() - 1].to_vec()),
        ("a whole JPEG inside", changed(30, &[4])),
        ("run lengths of no size", changed(30, &[1])),
        ("no width", changed(18, &[0; 4])),
        (
            "a size past any",
            changed(18, b"\xff\xff\xff\x7f\xff\xff\xff\x7f"),
        ),
        ("a palette past the pixels", changed(46, &[0xFF; 4])),
        ("pixels within the header", changed(10, &[20])),
        ("bytes before the pixels", {
            let mut bytes = plain.clone();
            bytes.splice(pixels as usize..pixels as usize, *b"SECRET");
            bytes[10..14].copy_from_slice(&(pixels + 6).to_le_bytes());
            bytes
        }),
        (
            "the path of a profile",
            newest_bitmap(b"KNIL", 6, b"SECRET"),
        ),
        (
            "a profile past the end",
            newest_bitmap(b"DEBM", 200, PROFILE),
        ),
        ("bytes before the profile", {
            let mut bytes = newest_bitmap(b"DEBM", 6, b"SECRETicc.icc.");
            bytes[14 + 112] += 6;
            bytes
        }),
    ];
    for (what, bytes) in refused {
        assert_refused(what, bytes);
    }
}

// ----- every format ----------------------------------------------------------------------

/// A picture in `format` with all that it can hold, turned as `orientation` says where it
/// can say so.
pub(crate) fn full(format: ImageFormat, orientation: u16) -> Vec<u8> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageFormat")]
    match format {
        ImageFormat::Jpeg => photo(orientation),
        ImageFormat::Png => snapshot(orientation),
        ImageFormat::WebP => webp_with(&camera(orientation, false)),
        ImageFormat::Gif => animation(),
        ImageFormat::Bmp => [&bitmap()[..], b"SECRET tail"].concat(),
        _ => panic!("no such picture"),
    }
}

/// What a photo of a phone is that keeps its pictures as HEIC.
pub(crate) fn heic() -> Vec<u8> {
    let mut bytes = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
    bytes.extend(b"\0\0\0\x20meta SECRET GPS 52.5163,13.3777");
    bytes
}

/// `bytes` cleaned: nothing in it tells anything, and cleaning it again, or only looking,
/// changes nothing.
fn cleaned(bytes: &[u8]) -> Vec<u8> {
    assert!(tells(bytes));
    assert_eq!(check("file", None, bytes), Ok(()));
    let clean = clean("file", None, bytes.to_vec()).unwrap();
    assert!(!tells(&clean), "{}", String::from_utf8_lossy(&clean));
    assert!(clean.len() <= bytes.len() + 4);
    assert_eq!(super::clean("file", None, clean.clone()), Ok(clean.clone()));
    clean
}

#[track_caller]
fn assert_refused(what: &str, bytes: &[u8]) {
    assert_eq!(
        clean("file", None, bytes.to_vec()),
        Err(CannotClean),
        "{what}"
    );
    assert_eq!(check("file", None, bytes), Err(CannotClean), "{what}");
}

fn decoder(bytes: &[u8], format: ImageFormat) -> impl ImageDecoder + '_ {
    ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .unwrap()
}

fn turn(bytes: &[u8], format: ImageFormat) -> Orientation {
    decoder(bytes, format).orientation().unwrap()
}

fn shown(frames: image::Frames<'_>) -> Vec<(RgbaImage, Delay)> {
    frames
        .map(|frame| {
            let frame = frame.unwrap();
            let delay = frame.delay();
            (frame.into_buffer(), delay)
        })
        .collect()
}

#[test]
fn nothing_but_the_picture_its_turn_and_its_colours_is_left() {
    for format in ALL {
        for orientation in 1..=8 {
            let bytes = full(format, orientation);
            let clean = cleaned(&bytes);
            let picture = |bytes: &[u8]| image::load_from_memory_with_format(bytes, format);
            assert_eq!(
                picture(&bytes).unwrap(),
                picture(&clean).unwrap(),
                "{format:?}"
            );
            assert_eq!(turn(&bytes, format), turn(&clean, format), "{format:?}");
            let profile = |bytes: &[u8]| decoder(bytes, format).icc_profile().unwrap();
            assert_eq!(profile(&bytes), profile(&clean), "{format:?}");
            if matches!(
                format,
                ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
            ) {
                assert_eq!(profile(&clean).as_deref(), Some(PROFILE), "{format:?}");
                let turned = Orientation::from_exif(orientation as u8).unwrap();
                assert_eq!(turn(&clean, format), turned, "{format:?}");
            }
        }
        // An orientation that is none is not written down.
        for orientation in [0, 9, 0x0106, 0xFFFF] {
            let clean = cleaned(&full(format, orientation));
            assert_eq!(clean, cleaned(&full(format, 1)), "{format:?}");
        }
    }
}

/// Cut anywhere before its end, a picture is refused; cut in what follows, it is as clean
/// as the whole.
#[test]
fn a_picture_cut_short_is_refused() {
    for format in ALL {
        let bytes = full(format, 6);
        let whole = cleaned(&bytes);
        let mut sound = 0;
        for end in 0..bytes.len() {
            let cut = &bytes[..end];
            match clean("a.png", None, cut.to_vec()) {
                Ok(clean) => {
                    assert_eq!(clean, whole, "{format:?} cut at {end}");
                    sound += 1;
                }
                Err(CannotClean) => {
                    assert_eq!(sound, 0, "{format:?} cut at {end}");
                }
            }
        }
        // Only what follows the picture could go.
        assert!((1..80).contains(&sound), "{format:?}: {sound}");
    }
}

/// Whatever is wrong with a byte: no panic, no longer file than the Exif block makes it,
/// and what comes out is clean by the same rules.
#[test]
fn a_picture_with_a_wrong_byte_is_refused_or_clean() {
    for format in ALL {
        let bytes = full(format, 6);
        for at in 0..bytes.len() {
            for wrong in [
                0x00,
                0x01,
                0x7F,
                0x80,
                0xFF,
                bytes[at] ^ 1,
                bytes[at] ^ 0x20,
            ] {
                let mut bytes = bytes.clone();
                bytes[at] = wrong;
                let looked = check("a.png", None, &bytes);
                let length = bytes.len();
                // (Looking does not read the result again, so where it cannot be cleaned
                // it may not say so.)
                if let Ok(clean) = clean("a.png", None, bytes) {
                    assert_eq!(looked, Ok(()));
                    assert!(clean.len() <= length + 4);
                    let again = super::clean("a.png", None, clean.clone());
                    assert_eq!(again, Ok(clean), "{format:?} at {at}: {wrong}");
                }
            }
        }
    }
}

/// A photo larger than the app shows is still the user's to send.
#[test]
fn a_picture_wider_than_the_app_shows_is_cleaned() {
    let wide = RgbaImage::new(crate::images::MAX_DECODE_SIDE + 1, 1);
    let bytes = png_of(&wide, false);
    assert_eq!(clean("a.png", None, bytes.clone()), Ok(bytes));
}

#[test]
fn a_file_that_is_no_picture_comes_back_as_it_is() {
    for (name, bytes) in [
        ("notes.txt", &b"SECRET notes"[..]),
        ("clip.mp4", b"\0\0\0\x18ftypmp42\0\0\0\0isommp42 GPS"),
        ("a.pdf", b"%PDF-1.7 SECRET"),
        ("empty", b""),
    ] {
        assert_eq!(clean(name, None, bytes.to_vec()), Ok(bytes.to_vec()));
        assert_eq!(check(name, Some("application/x-thing"), bytes), Ok(()));
    }
}

#[test]
fn a_picture_of_another_format_is_refused() {
    assert_refused("a HEIC photo", &heic());
    let text = b"no picture at all";
    assert_eq!(clean("a.heic", None, text.to_vec()), Err(CannotClean));
    assert_eq!(check("a.svg", None, text), Err(CannotClean));
    assert_eq!(
        clean("a", Some("image/avif"), text.to_vec()),
        Err(CannotClean)
    );
}

/// The seeds the fuzzer starts from (`fuzz/corpus/picture_metadata/`) get past the first
/// checks: each picture among them can be cleaned.
#[test]
fn the_fuzzers_pictures_can_be_cleaned() {
    let seeds =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz/corpus/picture_metadata");
    let mut formats = Vec::new();
    for seed in std::fs::read_dir(seeds).unwrap() {
        let path = seed.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        if let What::Cleanable(format) = what("file", None, &bytes) {
            assert!(clean("file", None, bytes).is_ok(), "{}", path.display());
            formats.push(format);
        }
    }
    assert!(ALL.iter().all(|format| formats.contains(format)));
}

#[test]
fn the_setting_is_off_unless_it_is_on() {
    assert_eq!(Metadata::default(), Metadata::Keep);
    assert_eq!(Metadata::from_setting(false), Metadata::Keep);
    assert_eq!(Metadata::from_setting(true), Metadata::Remove);
}
