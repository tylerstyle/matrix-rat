//! Which files are pictures, and which of those can be cleaned. A picture that is taken
//! for some other file would go out with all its metadata, so what counts is any sign:
//! its first bytes, its name, or the type it was given with.

use image::ImageFormat;

/// What a file is to [`super::clean`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// A picture of a format whose metadata can be removed.
    Cleanable(ImageFormat),
    /// A picture all the same: it is not sent.
    Uncleanable,
    /// Any other file: not looked into, and sent as it is.
    Other,
}

/// What the file called `name` is, given with the type `hint`, which begins with `head`
/// (or is `head` whole). Its bytes have the first word: a JPEG called `IMG_1.heic` can be
/// cleaned.
pub fn what(name: &str, hint: Option<&str>, head: &[u8]) -> What {
    if let Some(format) = cleanable(head) {
        return What::Cleanable(format);
    }
    if by_name(name) || hint.is_some_and(by_type) || by_bytes(head) || svg(head) {
        What::Uncleanable
    } else {
        What::Other
    }
}

/// What a file is by its name and its type alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// A picture: its bytes tell whether it can be cleaned.
    Picture,
    /// A picture of a format that cannot be, by all that is said of it.
    Uncleanable,
    /// Not known for a picture: its bytes may still say so.
    Other,
}

/// What a file called `name` and given with the type `hint` is, for one whose bytes are
/// not at hand. No word that it is no picture, or that it can be cleaned: that is
/// [`what`]'s to say, once they are.
pub fn told(name: &str, hint: &str) -> Told {
    if !by_name(name) && !by_type(hint) {
        return Told::Other;
    }
    let known = |format| {
        matches!(
            format,
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif
                | ImageFormat::Bmp
        )
    };
    let ending = name.trim_end().rsplit_once('.').map(|(_, ending)| ending);
    let by_ending = ending.and_then(ImageFormat::from_extension);
    let by_type = ImageFormat::from_mime_type(hint.trim());
    if by_ending.into_iter().chain(by_type).any(known) {
        Told::Picture
    } else {
        Told::Uncleanable
    }
}

/// The format of a picture that begins as one this module can clean. Letters alone do not
/// make one: a text may begin with "GIF89a" or "BM".
fn cleanable(head: &[u8]) -> Option<ImageFormat> {
    let format = image::guess_format(head).ok()?;
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageFormat")]
    let sure = match format {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP => true,
        // Each of its images ends with a zero.
        ImageFormat::Gif => head.contains(&0),
        ImageFormat::Bmp => super::bmp::header(head).is_some(),
        _ => false,
    };
    sure.then_some(format)
}

/// The endings of pictures, for a file whose bytes this module does not know or cannot
/// see. Those that other files are called by just as well (`raw`, `fit`, `hdr`) are not
/// here: such a picture is known by its bytes.
const ENDINGS: &[&str] = &[
    // Any browser's and any phone's.
    "apng", "avif", "avifs", "bmp", "dib", "gif", "heic", "heics", "heif", "heifs", "hif", "jfi",
    "jfif", "jif", "jpe", "jpeg", "jpg", "jxl", "livp", "mpo", "png", "svg", "svgz", "webp",
    // Scans, documents, older and rarer ones.
    "bpg", "cur", "dcm", "dds", "emf", "exr", "flif", "icns", "ico", "j2c", "j2k", "jng", "jp2",
    "jpc", "jpf", "jpm", "jps", "jpx", "jxr", "mng", "pam", "pbm", "pcx", "pgm", "pnm", "ppm",
    "qoi", "tga", "tif", "tiff", "wbmp", "wdp", "wmf", "xbm", "xpm",
    // Drawing programs'.
    "kra", "ora", "psb", "psd", "xcf", // Cameras' own (raw).
    "3fr", "arw", "cr2", "cr3", "crw", "dcr", "dng", "erf", "gpr", "iiq", "kdc", "mef", "mrw",
    "nef", "nrw", "orf", "pef", "raf", "rw2", "rwl", "sr2", "srw", "x3f",
];

fn by_name(name: &str) -> bool {
    let ending = name.trim_end().rsplit_once('.').map(|(_, ending)| ending);
    ending.is_some_and(|ending| {
        ENDINGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ending))
    })
}

fn by_type(hint: &str) -> bool {
    let hint = hint.trim_start().as_bytes();
    hint.get(..6)
        .is_some_and(|kind| kind.eq_ignore_ascii_case(b"image/"))
}

/// What the files of picture formats begin with, all of them formats that this module
/// does not clean.
const BEGINNINGS: &[&[u8]] = &[
    // TIFF, and with it most cameras' own formats (DNG, NEF, CR2, ARW, ...); BigTIFF.
    b"II*\0",
    b"MM\0*",
    b"II+\0",
    b"MM\0+",
    // Cameras' own that are not quite TIFF: Olympus, Panasonic, Fujifilm, an older
    // Canon, Minolta, Sigma.
    b"IIRO",
    b"IIRS",
    b"MMOR",
    b"IIU\0",
    b"FUJIFILMCCD-RAW",
    b"II\x1a\0\0\0HEAPCCDR",
    b"\0MRM",
    b"FOVb",
    // JPEG XL (bare, and in its container), JPEG 2000 (the same), JPEG XR.
    b"\xff\x0a",
    b"\0\0\0\x0cJXL \r\n\x87\n",
    b"\0\0\0\x0cjP  \r\n\x87\n",
    b"\xff\x4f\xff\x51",
    b"II\xbc\x01",
    // Photoshop, GIMP.
    b"8BPS\0",
    b"gimp xcf ",
    // OpenEXR, Radiance, FITS.
    b"\x76\x2f\x31\x01",
    b"#?RADIANCE",
    b"#?RGBE",
    b"SIMPLE  =",
    // DirectDraw, BPG, the relatives of PNG, a placeable Windows metafile.
    b"DDS \x7c\0\0\0",
    b"BPG\xfb",
    b"\x8aMNG\r\n\x1a\n",
    b"\x8bJNG\r\n\x1a\n",
    b"\xd7\xcd\xc6\x9a\0\0",
];

/// The brands of the pictures that are built as an MP4 is: HEIC, AVIF and their kin, and
/// Canon's CR3.
const BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs", b"mif1", b"mif2",
    b"mif3", b"msf1", b"miaf", b"avif", b"avis", b"avio", b"avci", b"avcs", b"vvic", b"vvis",
    b"jpeg", b"jpgs", b"j2ki", b"j2is", b"crx ",
];

fn by_bytes(head: &[u8]) -> bool {
    BEGINNINGS.iter().any(|begins| head.starts_with(begins))
        || branded(head)
        || icon(head)
        || portable_map(head)
        // QOI: how many channels, and which colours. DICOM: after 128 bytes of nothing.
        || (head.starts_with(b"qoif") && matches!(head.get(12..14), Some([3 | 4, 0 | 1])))
        || head.get(128..132).is_some_and(|name| name == b"DICM")
}

/// A `ftyp` box that names one of [`BRANDS`], as what the file is or as what it can be
/// read as too.
fn branded(head: &[u8]) -> bool {
    let Some(&[a, b, c, d, b'f', b't', b'y', b'p']) = head.get(..8) else {
        return false;
    };
    // A few dozen bytes; one that says more is not read further than this.
    let length = u32::from_be_bytes([a, b, c, d]).min(1024) as usize;
    let end = length.min(head.len());
    let (brands, _) = head.get(8..end).unwrap_or_default().as_chunks::<4>();
    // The second is no brand but a version.
    brands
        .iter()
        .enumerate()
        .any(|(n, brand)| n != 1 && BRANDS.contains(&brand))
}

/// A Windows icon or cursor: its first entry has a byte that is always zero, a size, and
/// lies behind the list.
fn icon(head: &[u8]) -> bool {
    let Some(
        &[
            0,
            0,
            1 | 2,
            0,
            low,
            high,
            _,
            _,
            _,
            0,
            _,
            _,
            _,
            _,
            s0,
            s1,
            s2,
            s3,
            o0,
            o1,
            o2,
            o3,
        ],
    ) = head.get(..22)
    else {
        return false;
    };
    let count = u32::from(u16::from_le_bytes([low, high]));
    let (size, offset) = (
        u32::from_le_bytes([s0, s1, s2, s3]),
        u32::from_le_bytes([o0, o1, o2, o3]),
    );
    count > 0 && size > 0 && offset >= 6 + 16 * count
}

/// PBM, PGM, PPM (`P1` to `P6`): then a width and a height in digits, with comments
/// between them. `P7` (PAM): then names of its own. A text that begins with "P1" is none.
fn portable_map(head: &[u8]) -> bool {
    if head.starts_with(b"P7\nWIDTH ") || head.starts_with(b"P7\n#") {
        return true;
    }
    let Some([b'P', b'1'..=b'6', rest @ ..]) = head.get(..head.len().min(1024)) else {
        return false;
    };
    let mut rest = rest;
    for _ in 0..2 {
        let begins = rest.trim_ascii_start();
        if begins.len() == rest.len() {
            return false;
        }
        rest = begins;
        while let Some(comment) = rest.strip_prefix(b"#") {
            let end = comment.iter().position(|byte| *byte == b'\n');
            let after = end.and_then(|end| comment.get(end..)).unwrap_or_default();
            rest = after.trim_ascii_start();
        }
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        rest = rest.get(digits..).unwrap_or_default();
    }
    rest.first().is_none_or(u8::is_ascii_whitespace)
}

/// An SVG picture: an XML text whose first element is `svg`. (A page with such a picture
/// in it is a page.) In UTF-16 its letters are the same, with zeros between them.
fn svg(head: &[u8]) -> bool {
    let narrow: Vec<u8>;
    let mut rest = match head {
        [0xFF, 0xFE, wide @ ..] | [0xFE, 0xFF, wide @ ..] => {
            let begins = wide.iter().take(16 * 1024);
            narrow = begins.copied().filter(|byte| *byte != 0).collect();
            narrow.as_slice()
        }
        [0xEF, 0xBB, 0xBF, text @ ..] => text,
        text => text,
    };
    let after = |text: &[u8], end: &[u8]| {
        let at = text.windows(end.len()).position(|part| part == end)?;
        Some(at + end.len())
    };
    // Each turn passes over one thing that may stand before the first element.
    loop {
        rest = rest.trim_ascii_start();
        let passed = if rest.starts_with(b"<?") {
            after(rest, b"?>")
        } else if rest.starts_with(b"<!--") {
            after(rest, b"-->")
        } else {
            break;
        };
        rest = passed.and_then(|end| rest.get(end..)).unwrap_or_default();
    }
    let Some(tag) = rest.strip_prefix(b"<") else {
        return false;
    };
    // The document says what its first element is; else the element itself, whose name may
    // have a prefix.
    let named = tag
        .strip_prefix(b"!DOCTYPE")
        .map(<[u8]>::trim_ascii_start)
        .unwrap_or(tag);
    let end = named
        .iter()
        .take(64)
        .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/' | b'['));
    let name = end.and_then(|end| named.get(..end)).unwrap_or(named);
    name.rsplit(|byte| *byte == b':').next() == Some(b"svg")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp(brands: &[&[u8; 4]]) -> Vec<u8> {
        let mut head = (8 + 4 * brands.len() as u32).to_be_bytes().to_vec();
        head.extend_from_slice(b"ftyp");
        brands
            .iter()
            .for_each(|brand| head.extend_from_slice(*brand));
        head.extend_from_slice(b"\0\0\0\x08mdat");
        head
    }

    /// What must not slip through as "some other file": a photo no name gives away.
    #[test]
    fn a_picture_that_cannot_be_cleaned_is_known_by_its_first_bytes() {
        let pictures: &[(&str, Vec<u8>)] = &[
            ("HEIC", ftyp(&[b"heic", b"\0\0\0\0", b"mif1", b"heic"])),
            ("HEIC by a brand it can be read as", {
                ftyp(&[b"MiHE", b"\0\0\0\0", b"mif1"])
            }),
            ("AVIF", ftyp(&[b"avif", b"\0\0\0\0", b"avif", b"mif1"])),
            ("CR3", ftyp(&[b"crx ", b"\0\0\0\x01", b"isom"])),
            ("TIFF, DNG", b"II*\0\x08\0\0\0".to_vec()),
            ("TIFF, NEF", b"MM\0*\0\0\0\x08".to_vec()),
            ("BigTIFF", b"II+\0\x08\0\0\0".to_vec()),
            ("Olympus", b"IIRO\x08\0\0\0".to_vec()),
            ("Panasonic", b"IIU\0\x18\0\0\0".to_vec()),
            ("Fujifilm", b"FUJIFILMCCD-RAW 0201".to_vec()),
            ("JPEG XL", b"\xff\x0a\xfa\x1f".to_vec()),
            ("JPEG XL in its container", {
                b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftyp".to_vec()
            }),
            ("JPEG 2000", b"\0\0\0\x0cjP  \r\n\x87\n\0\0".to_vec()),
            ("JPEG XR", b"II\xbc\x01\x20\0\0\0".to_vec()),
            ("Photoshop", b"8BPS\0\x01\0\0".to_vec()),
            ("GIMP", b"gimp xcf file\0".to_vec()),
            ("OpenEXR", b"\x76\x2f\x31\x01\x02\0".to_vec()),
            ("icon", {
                b"\0\0\x01\0\x01\0\x10\x10\0\0\x01\0\x20\0\x68\x04\0\0\x16\0\0\0".to_vec()
            }),
            ("PPM", b"P6\n# made by a scanner\n640 480\n255\n".to_vec()),
            ("QOI", b"qoif\0\0\0\x10\0\0\0\x10\x04\0".to_vec()),
        ];
        for (name, head) in pictures {
            assert_eq!(what("file", None, head), What::Uncleanable, "{name}");
            // A name that says otherwise changes nothing.
            assert_eq!(what("notes.txt", None, head), What::Uncleanable, "{name}");
            assert_eq!(
                what("clip.mp4", Some("video/mp4"), head),
                What::Uncleanable,
                "{name}"
            );
        }
    }

    #[test]
    fn an_svg_is_known_by_its_first_element() {
        let wide: Vec<u8> = "\u{feff}<?xml version=\"1.0\"?><svg xmlns=\"x\"/>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for text in [
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
            b"<svg>",
            b"\xef\xbb\xbf\n <?xml version=\"1.0\"?>\n<!-- Generator: x -->\n<!-- > -->\n<svg ",
            b"<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x\" [ <!ENTITY a \"b\"> ]>\n<svg>",
            b"<svg:svg xmlns:svg=\"http://www.w3.org/2000/svg\">",
            &wide,
        ] {
            assert_eq!(what("drawing", None, text), What::Uncleanable, "{text:?}");
            assert_eq!(what("drawing.xml", None, text), What::Uncleanable);
        }
        for text in [
            &b"<!DOCTYPE html><html><body><svg></svg></body></html>"[..],
            b"<svgx>",
            b"<?xml version=\"1.0\"?><gpx></gpx>",
            b"<?xml version=\"1.0\"",
            b"<!-- never closed <svg>",
            b"the element <svg> is a picture",
            b"<",
            b"",
        ] {
            assert_eq!(what("notes", None, text), What::Other, "{text:?}");
        }
    }

    #[test]
    fn a_picture_by_its_name_or_type_alone_cannot_be_cleaned() {
        for name in [
            "IMG_1.HEIC",
            "a.b.heif",
            "x.avif",
            "scan.tiff",
            "scan.TIF",
            "a.jxl",
            "logo.svg",
            "logo.svgz",
            "raw.dng",
            "raw.CR3",
            "raw.nef",
            "raw.arw",
            "me.jpg",
            "me.png ",
            "x.psd",
        ] {
            assert_eq!(what(name, None, b"no picture"), What::Uncleanable, "{name}");
        }
        for hint in ["image/heic", "IMAGE/HEIC", " image/*", "image/svg+xml; a=b"] {
            assert_eq!(
                what("blob", Some(hint), &[0, 159, 146]),
                What::Uncleanable,
                "{hint}"
            );
        }
        // What its bytes are counts for more than what it is called.
        assert_eq!(
            what("IMG_1.heic", Some("image/heic"), &[0xFF, 0xD8, 0xFF, 0xE1]),
            What::Cleanable(ImageFormat::Jpeg)
        );
    }

    #[test]
    fn a_file_whose_bytes_are_not_at_hand_is_known_by_its_name_and_type() {
        let cases = [
            ("photo.jpg", "image/jpeg", Told::Picture),
            ("photo.JPG", "", Told::Picture),
            ("photo", "image/webp", Told::Picture),
            ("IMG_1.heic", "", Told::Uncleanable),
            ("IMG_1", "image/heic", Told::Uncleanable),
            ("IMG_1.dng", "application/octet-stream", Told::Uncleanable),
            // One of the two may be wrong: its bytes tell.
            ("IMG_1.heic", "image/jpeg", Told::Picture),
            ("notes.txt", "text/plain", Told::Other),
            ("clip.mov", "video/quicktime", Told::Other),
            ("", "", Told::Other),
        ];
        for (name, hint, expected) in cases {
            assert_eq!(told(name, hint), expected, "{name} {hint}");
        }
    }

    /// Every name and type the app itself takes for a picture's.
    #[test]
    fn what_goes_out_with_the_type_of_a_picture_is_one_here() {
        for (ending, mime) in crate::upload::tests::types_by_ending() {
            let name = format!("file.{ending}");
            let picture = mime.starts_with("image/");
            let expected = if picture {
                What::Uncleanable
            } else {
                What::Other
            };
            assert_eq!(what(&name, None, b"some text"), expected, "{ending}");
        }
    }

    #[test]
    fn other_files_are_not_taken_for_pictures() {
        let others: &[(&str, &[u8])] = &[
            ("notes.txt", b"GIF89a is a format"),
            (
                "notes.txt",
                b"BMW, Audi, and a list of others that is long enough",
            ),
            ("notes.txt", b"P1 is urgent, P2 can wait"),
            ("notes.txt", b"P1 2 people, 3 cars"),
            ("notes.txt", b"8BPS is Photoshop's"),
            ("notes.txt", b"qoif is short for a format"),
            ("notes.txt", b"MM. II. DDS "),
            (
                "clip.mp4",
                b"\0\0\0\x18ftypmp42\0\0\0\0isommp42\0\0\0\x08free",
            ),
            ("clip.mov", b"\0\0\0\x14ftypqt  \0\0\0\0qt  \0\0\0\x08wide"),
            // The version of a brand is none.
            ("clip.mp4", b"\0\0\0\x14ftypmp42mif1isom\0\0\0\x08free"),
            ("a.ogg", b"OggS\0\x02"),
            ("a.wav", b"RIFF\x24\0\0\0WAVEfmt "),
            ("a.pdf", b"%PDF-1.7"),
            ("track.fit", b"\x0e\x10\x43\x08\0\0\0\0.FIT"),
            ("a.bin", b"\0\0\x01\0"),
            ("a.bin", &[0; 200]),
            ("heic", b"no ending"),
            ("", b""),
        ];
        for (name, head) in others {
            assert_eq!(what(name, None, head), What::Other, "{name} {head:?}");
        }
    }

    /// No name, no type and no start of a file makes it panic.
    #[test]
    fn any_start_of_a_file_is_answered() {
        let heads: Vec<Vec<u8>> = BEGINNINGS
            .iter()
            .map(|begins| begins.to_vec())
            .chain([
                ftyp(BRANDS),
                b"P6\n#".to_vec(),
                b"P1 1".to_vec(),
                b"<!DOCTYPE".to_vec(),
                b"<?xml?><!---->".to_vec(),
                b"qoif".to_vec(),
                b"BM".to_vec(),
                b"\xff\xfe".to_vec(),
                b"\xff\xff\xff\xffftyp".to_vec(),
            ])
            .collect();
        for head in heads {
            for end in 0..=head.len() {
                let _ = what("", Some(""), &head[..end]);
                let _ = what("é.é", Some("éé"), &head[..end]);
            }
        }
    }
}
