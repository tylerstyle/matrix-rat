use std::io::Cursor;
use std::path::PathBuf;

use image::ImageFormat;

use super::*;
use crate::files::BrowserThumbnail;
use crate::images::BlurHash;
use crate::picture_metadata::Metadata;
use crate::picture_metadata::tests::{full, heic};

/// A folder of its own for one test, removed when dropped.
pub(crate) struct Scratch(pub PathBuf);

/// Every ending the app knows, and the type a file of that name is sent with.
pub(crate) fn types_by_ending() -> impl Iterator<Item = (&'static str, &'static str)> {
    BY_EXTENSION.iter().copied()
}

impl Scratch {
    pub(crate) fn new(test: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-upload-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    pub(crate) fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    crate::images::demo_picture(width, height)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

pub(crate) fn bytes(name: &str, mime: &str, data: &[u8]) -> Source {
    Source::Bytes {
        name: name.to_owned(),
        mime: mime.to_owned(),
        data: data.into(),
        video: None,
        small: None,
    }
}

/// A big file is taken as the browser holds it: its name made safe, its size as
/// given; never read whole (it goes in slices, `matrix::big_upload`).
#[test]
fn a_big_file_is_taken_without_being_read() {
    let file = crate::files::PickedFile::from_bytes("../holiday.mov", "", vec![7; 100]);
    let chosen = chosen(Source::Picked(file.clone())).unwrap();
    assert_eq!(chosen.name, "holiday.mov");
    assert_eq!(chosen.size, 100);
    assert_eq!(chosen.source, Source::Picked(file));
    assert_eq!(format!("{chosen:?}"), "Chosen(100 bytes)");
    assert_eq!(format!("{:?}", chosen.source), "Picked(100 bytes)");
    let refused = prepare_source(&chosen.source, Metadata::Keep, None)
        .err()
        .unwrap()
        .told();
    assert_eq!(refused, "holiday.mov is too large to be read at once");
}

#[test]
fn names_of_files_given_as_bytes_are_made_safe() {
    assert_eq!(bytes_name("holiday.jpg"), "holiday.jpg");
    assert_eq!(bytes_name("../../etc/passwd"), "passwd");
    assert_eq!(bytes_name("C:\\Users\\me\\plan.pdf"), "plan.pdf");
    assert_eq!(bytes_name("a\u{1b}[31m\nb.txt"), "a[31m b.txt");
    assert_eq!(bytes_name("  spaced.txt  "), "spaced.txt");
    for nothing in ["", "   ", "dir/", "..", "."] {
        assert_eq!(bytes_name(nothing), "file", "{nothing:?}");
    }
}

#[test]
fn bytes_become_a_chip_of_their_name_and_size() {
    let file = chosen(bytes("../secret/notes.txt", "text/plain", b"hello")).unwrap();
    assert_eq!((file.name.as_str(), file.size), ("notes.txt", 5));
    assert_eq!(file.path(), None);
    // The source keeps what it was given; only what is shown is cleaned.
    assert!(matches!(&file.source, Source::Bytes { name, .. } if name == "../secret/notes.txt"));
    // Never the name, nor the content, in a log.
    assert_eq!(format!("{file:?}"), "Chosen(5 bytes)");
    assert_eq!(format!("{:?}", file.source), "Bytes(5 bytes)");
    assert_eq!(
        format!("{:?}", Source::Path("/home/me/secret.pdf".into())),
        "Path"
    );
    assert_eq!(
        format!(
            "{:?}",
            crate::files::Picked::TooLarge {
                name: "secret.mkv".into(),
                size: 7
            }
        ),
        "TooLarge(7 bytes)"
    );
    assert_eq!(
        format!("{:?}", crate::files::Picked::Read(file.source)),
        "Read(Bytes(5 bytes))"
    );
}

/// A small version as the browser hands one over: JPEG by its first bytes.
pub(super) fn browser_jpeg(width: u32, height: u32, len: usize) -> BrowserThumbnail {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
    bytes.resize(len.max(4), 0);
    BrowserThumbnail {
        width,
        height,
        mime: "image/jpeg",
        bytes: bytes.into(),
        blurhash: BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
    }
}

/// A JPEG of `width`×`height`, as a camera might store it.
pub(super) fn jpeg_of(width: u32, height: u32) -> Vec<u8> {
    let mut jpeg = Vec::new();
    crate::images::demo_picture(width, height)
        .to_rgb8()
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut jpeg, 80,
        ))
        .unwrap();
    jpeg
}

/// `jpeg` with an EXIF note that it is to be turned by 90 degrees to be seen.
pub(super) fn turned(jpeg: &[u8]) -> Vec<u8> {
    let mut turned = jpeg[..2].to_vec();
    turned.extend(b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0");
    turned.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    turned.extend(&jpeg[2..]);
    turned
}

// ----- the metadata of pictures (`remove_picture_metadata`) -----------------------

/// Pictures whose metadata cannot be removed, by their bytes, their name or their type
/// alone: each of them would go out as a plain file if nobody looked.
pub(crate) fn uncleanable() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let damaged = full(ImageFormat::Jpeg, 6);
    let damaged = damaged[..damaged.len() / 2].to_vec();
    vec![
        ("IMG_1.heic", "image/heic", heic()),
        ("nothing says so", "", heic()),
        ("IMG_2.avif", "", b"\0\0\0\x14ftypavif\0\0\0\0avif".to_vec()),
        ("scan.tif", "image/tiff", b"II*\0\x08\0\0\0 SECRET".to_vec()),
        ("IMG_3.DNG", "", b"MM\0*\0\0\0\x08 SECRET".to_vec()),
        ("raw", "", b"II*\0\x08\0\0\0 SECRET".to_vec()),
        ("new.jxl", "", b"\xff\x0a SECRET".to_vec()),
        (
            "drawing.svg",
            "image/svg+xml",
            b"<svg><!-- SECRET --></svg>".to_vec(),
        ),
        ("drawing", "", b"<?xml version=\"1.0\"?><svg/>".to_vec()),
        (
            "by its name.nef",
            "application/octet-stream",
            b"SECRET".to_vec(),
        ),
        ("by its type", "image/x-new", b"SECRET".to_vec()),
        ("damaged.jpg", "image/jpeg", damaged),
    ]
}
