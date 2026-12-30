use std::io::Cursor;

use image::ImageFormat;

use super::{
    Prepared, Small, big_file, big_file_type, bytes_can_be_cleaned, prepare_bytes, prepare_known,
    prepare_source, prepare_source_as, prepare_source_with_progress, prepared,
};
use crate::files::{BrowserThumbnail, Source, VideoMeta};
use crate::movie::Movie;
use crate::picture_metadata::tests::{full, tells};
use crate::picture_metadata::{self, Metadata};
use crate::upload::NotReady;
use crate::upload::disk::prepare;
#[cfg(not(target_family = "wasm"))]
use crate::upload::disk::{can_be_cleaned, prepare_with_progress};
use crate::upload::tests::{Scratch, browser_jpeg, bytes, jpeg_of, png, turned, uncleanable};

/// What a big file's message says comes from its name, the type it was given and
/// its first bytes; a big picture is sent as a file of its type, never decoded.
#[test]
fn a_big_file_is_named_and_typed_from_its_head() {
    assert_eq!(
        big_file_type("film.mkv", "", b"\x1aE\xdf\xa3"),
        "video/x-matroska"
    );
    assert_eq!(big_file_type("notes", "", b"plain words\n"), "text/plain");
    assert_eq!(
        big_file_type("data", "application/x-thing", &[0, 1, 2]),
        "application/x-thing"
    );
    assert_eq!(
        big_file_type("data", "", &[0, 1, 2]),
        "application/octet-stream"
    );
    let mut head = vec![0x89, b'P', b'N', b'G'];
    let picture = big_file(
        "huge.png".into(),
        "image/png".into(),
        crate::files::BIG_FILE + 1,
        &mut head,
        None,
        None,
        None,
    );
    assert_eq!(picture.mime, "image/png");
    assert!(picture.picture.is_none() && picture.video.is_none() && !picture.rewritten);

    // A <= BIG_FILE picture that spilled out of a multi-file browser batch keeps its
    // header dimensions and validated browser thumbnail; a > BIG_FILE picture stays a file.
    let mut full_png = png(1600, 1200);
    let thumb_bytes = png(320, 240);
    let small = BrowserThumbnail {
        bytes: thumb_bytes.into(),
        mime: "image/png",
        width: 320,
        height: 240,
        blurhash: None,
    };
    let spilled = big_file(
        "photo.dat".into(),
        "application/octet-stream".into(),
        crate::files::BIG_FILE,
        &mut full_png,
        None,
        None,
        Some(&small),
    );
    assert_eq!(spilled.mime, "image/png");
    let pic = spilled
        .picture
        .expect("spilled <= BIG_FILE photo stays a picture");
    assert_eq!((pic.width, pic.height), (1600, 1200));
    assert_eq!(
        pic.thumbnail.as_ref().map(|t| (t.width, t.height, t.mime)),
        Some((320, 240, "image/png"))
    );

    let oversized = big_file(
        "huge.png".into(),
        "image/png".into(),
        crate::files::BIG_FILE + 1,
        &mut full_png,
        None,
        None,
        Some(&small),
    );
    assert!(oversized.picture.is_none());
}

/// An iPhone's QuickTime video goes as an MP4 on the big files' way too: the brand
/// in its first bytes rewritten, its name `.mp4`; its size from its boxes, and the
/// browser's poster and length taking precedence where they are given.
#[test]
fn a_big_quicktime_video_becomes_an_mp4_from_its_head() {
    let file = crate::movie::tests::iphone_mov(b"hvc1", true);
    let movie = Movie::read(&file);
    let mut head = file[..64].to_vec();
    let mime = big_file_type("IMG_0042.MOV", "video/quicktime", &head);
    assert_eq!(mime, "video/quicktime");
    let big = big_file(
        "IMG_0042.MOV".into(),
        mime,
        file.len() as u64,
        &mut head,
        movie,
        None,
        None,
    );
    assert_eq!(big.name, "IMG_0042.mp4");
    assert_eq!(big.mime, "video/mp4");
    assert!(big.rewritten);
    assert_eq!(&head[8..12], b"mp42");
    assert_eq!(head[20..], file[20..64]);
    let video = big.video.unwrap();
    assert!(video.width > 0 && video.height > 0);
    // Given by the browser, its figures stand.
    let given = VideoMeta {
        width: 640,
        height: 360,
        duration: None,
        thumbnail: None,
    };
    let mut head = file[..64].to_vec();
    let big = big_file(
        "clip.mov".into(),
        "video/quicktime".into(),
        file.len() as u64,
        &mut head,
        movie,
        Some(&given),
        None,
    );
    let video = big.video.unwrap();
    assert_eq!((video.width, video.height), (640, 360));
    assert_eq!(video.duration, movie.unwrap().duration);
    // Without its boxes it is no movie anyone can vouch for: it stays as it is.
    let mut head = file[..64].to_vec();
    let big = big_file(
        "a.mov".into(),
        "video/quicktime".into(),
        file.len() as u64,
        &mut head,
        None,
        None,
        None,
    );
    assert_eq!(
        (big.name.as_str(), big.mime.as_str()),
        ("a.mov", "video/quicktime")
    );
    assert!(!big.rewritten && big.video.is_none());
    assert_eq!(head, file[..64]);
}

#[test]
fn bytes_are_prepared_as_a_file_read_from_disk_is() {
    let scratch = Scratch::new("bytes");
    // A picture: its type and size by its content, and a small version.
    let picture = png(1600, 900);
    let prepared = prepare_bytes(
        "large.dat".into(),
        "",
        &picture,
        None,
        None,
        Metadata::Keep,
        None,
    )
    .unwrap();
    assert_eq!(prepared.mime, "image/png");
    assert_eq!(prepared.bytes, picture);
    let size = prepared.picture.as_ref().unwrap();
    assert_eq!((size.width, size.height), (1600, 900));
    let small = size.thumbnail.as_ref().unwrap();
    assert_eq!((small.width, small.height), (800, 450));
    // Read from disk, the same file comes out the same.
    let from_disk = prepare(&scratch.file("large.dat", &picture), Metadata::Keep, None).unwrap();
    assert_eq!(from_disk.mime, prepared.mime);
    assert_eq!(
        from_disk.picture.unwrap().thumbnail.unwrap().bytes,
        small.bytes
    );

    let mime = |name: &str, hint: &str, content: &[u8]| {
        let prepared =
            prepare_bytes(name.into(), hint, content, None, None, Metadata::Keep, None).unwrap();
        assert!(prepared.picture.is_none());
        prepared.mime
    };
    // The name first, as for a file on disk; the type the browser gave only for
    // names this app does not know; then the content.
    assert_eq!(
        mime("a.pdf", "application/x-whatever", b"%PDF"),
        "application/pdf"
    );
    assert_eq!(
        mime("app.js", "text/javascript", b"let a;"),
        "text/javascript"
    );
    assert_eq!(
        mime(
            "data.bin",
            "application/vnd.example+json; charset=utf-8",
            b"{}"
        ),
        "application/vnd.example+json"
    );
    assert_eq!(mime("notes", "", b"plain words"), "text/plain");
    assert_eq!(
        mime("notes", "application/octet-stream", b"words"),
        "text/plain"
    );
    assert_eq!(
        mime(
            "notes",
            "application/octet-stream; charset=binary",
            b"words"
        ),
        "text/plain"
    );
    // A wildcard names no type: never sent as one.
    assert_eq!(mime("notes", "*/*", b"words"), "text/plain");
    assert_eq!(
        mime("blob", "image/*", &[0, 159, 146]),
        "application/octet-stream"
    );
    assert_eq!(
        mime("blob", "*/plain", &[0, 159, 146]),
        "application/octet-stream"
    );
    assert_eq!(
        mime("blob", "not a type", &[0, 159, 146]),
        "application/octet-stream"
    );
    assert_eq!(mime("fake.png", "image/png", b"not a png"), "image/png");

    // The server's limit, as for a file on disk.
    assert_eq!(
        prepare_bytes(
            "big.bin".into(),
            "",
            &[0; 2000],
            None,
            None,
            Metadata::Keep,
            Some(1999)
        )
        .err()
        .unwrap()
        .told(),
        "big.bin is too large: 2.0 kB, the server takes up to 1.9 kB"
    );
    assert!(
        prepare_bytes(
            "big.bin".into(),
            "",
            &[0; 2000],
            None,
            None,
            Metadata::Keep,
            Some(2000)
        )
        .is_ok()
    );

    // Either source, under the name it is shown with; or another.
    let source = bytes("dir/song.ogg", "audio/ogg", b"OggS....");
    assert_eq!(
        prepare_source(&source, Metadata::Keep, None).unwrap().name,
        "song.ogg"
    );
    assert_eq!(
        prepare_source_as(&source, "The voice message".into(), Metadata::Keep, Some(3))
            .err()
            .unwrap()
            .told(),
        "The voice message is too large: 8 B, the server takes up to 3 B"
    );
    let path = scratch.file("x.txt", b"x");
    assert_eq!(
        prepare_source(&Source::Path(path), Metadata::Keep, None)
            .unwrap()
            .name,
        "x.txt"
    );
}

/// In the browser a picture is never decoded for its small version: a phone's
/// photo would take its whole pixel size in wasm memory, which never shrinks. It
/// goes with its size, and with the browser's small version where there is one.
#[test]
fn the_browser_never_decodes_a_picture_to_send() {
    assert!(matches!(Small::for_bytes(None, false), Small::Given(None)));
    assert!(matches!(Small::for_bytes(None, true), Small::Decode));
    let given = browser_jpeg(800, 466, 2_000);
    assert!(matches!(
        Small::for_bytes(Some(&given), true),
        Small::Given(Some(_))
    ));

    let large = png(1200, 700);
    // Natively: decoded here, a small version made.
    let made = prepared(
        "a.png".to_owned(),
        large.clone(),
        None,
        None,
        Small::Decode,
        Metadata::Keep,
    )
    .unwrap();
    let picture = made.picture.unwrap();
    assert_eq!((picture.width, picture.height), (1200, 700));
    assert!(picture.thumbnail.is_some());
    assert!(picture.blurhash.is_some());
    // Not decoded: the size from the header, no small version.
    let header_only = prepared(
        "a.png".to_owned(),
        large.clone(),
        None,
        None,
        Small::Given(None),
        Metadata::Keep,
    )
    .unwrap();
    assert_eq!(header_only.mime, "image/png");
    let picture = header_only.picture.unwrap();
    assert_eq!((picture.width, picture.height), (1200, 700));
    assert!(picture.thumbnail.is_none());
    assert!(picture.blurhash.is_none());
    // The browser's small version goes along as it was made.
    let with_small = prepared(
        "a.png".to_owned(),
        large,
        None,
        None,
        Small::Given(Some(&given)),
        Metadata::Keep,
    )
    .unwrap();
    let picture = with_small.picture.unwrap();
    assert_eq!(picture.blurhash, given.blurhash);
    let small = picture.thumbnail.unwrap();
    assert_eq!(
        (small.width, small.height, small.mime, small.bytes.len()),
        (800, 466, "image/jpeg", 2_000)
    );
}

/// What a camera wrote into a photo goes out with it, from the app and from an
/// agent; the small version made here has none of it. (Said in docs/SETTINGS.md,
/// "Picture metadata", and in docs/AUTOMATION.md: to be changed there too, should this
/// change.)
#[test]
fn a_photo_is_sent_with_what_its_camera_wrote_into_it() {
    let photo = turned(&jpeg_of(1200, 700));
    let holds = |bytes: &[u8]| bytes.windows(6).any(|part| part == b"Exif\0\0");
    assert!(holds(&photo));
    let from_app = prepared(
        "a.jpg".to_owned(),
        photo.clone(),
        None,
        None,
        Small::Decode,
        Metadata::Keep,
    )
    .unwrap();
    let from_agent = prepare_known(
        "a.jpg".to_owned(),
        "image/jpeg",
        photo.clone(),
        Metadata::Keep,
        None,
    )
    .unwrap();
    for made in [from_app, from_agent] {
        assert_eq!(made.bytes, photo);
        let picture = made.picture.unwrap();
        assert_eq!((picture.width, picture.height), (700, 1200));
        assert!(!holds(&picture.thumbnail.expect("a small version").bytes));
    }
}

#[test]
fn big_file_keeps_unparseable_spilled_heic_as_image_up_to_big_file_and_file_above() {
    // Minimal ISO-BMFF `ftypheic` box: image 0.25's guess_format does not parse HEIC,
    // yet <= BIG_FILE spilled photos must still go as `m.image` (matching in-memory).
    let mut heic_head = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".to_vec();
    let mime = big_file_type("IMG_0001.heic", "image/heic", &heic_head);
    assert_eq!(mime, "image/heic");

    let spilled = big_file(
        "IMG_0001.heic".to_owned(),
        mime.clone(),
        6 * 1000 * 1000,
        &mut heic_head,
        None,
        None,
        None,
    );
    assert!(spilled.is_image, "spilled <= BIG_FILE HEIC must be m.image");
    assert!(spilled.picture.is_none());

    let huge = big_file(
        "IMG_0001.heic".to_owned(),
        mime,
        crate::files::BIG_FILE + 1,
        &mut heic_head,
        None,
        None,
        None,
    );
    assert!(!huge.is_image, "> BIG_FILE HEIC must remain m.file");
    assert!(huge.picture.is_none());
}

const CLEANABLE: [ImageFormat; 5] = [
    ImageFormat::Jpeg,
    ImageFormat::Png,
    ImageFormat::WebP,
    ImageFormat::Gif,
    ImageFormat::Bmp,
];

fn in_memory(name: &str, mime: &str, data: &[u8]) -> Source {
    Source::Bytes {
        name: name.to_owned(),
        mime: mime.to_owned(),
        data: data.into(),
        video: None,
        small: None,
    }
}

/// With the setting off not one byte of any file changes, whatever way it comes, and
/// what cannot be cleaned goes as it always did.
#[test]
fn with_picture_metadata_kept_every_file_goes_as_it_is() {
    let scratch = Scratch::new("metadata-kept");
    let mut files: Vec<(String, String, Vec<u8>)> = CLEANABLE
        .iter()
        .map(|format| {
            let ending = format.extensions_str()[0];
            let mime = format.to_mime_type().to_owned();
            (format!("photo.{ending}"), mime, full(*format, 6))
        })
        .collect();
    for (name, mime, bytes) in uncleanable() {
        files.push((name.to_owned(), mime.to_owned(), bytes));
    }
    files.push((
        "notes.txt".into(),
        "text/plain".into(),
        b"GPS notes".to_vec(),
    ));
    for (name, mime, bytes) in files {
        let source = in_memory(&name, &mime, &bytes);
        let sent = prepare_source(&source, Metadata::Keep, None).unwrap();
        assert_eq!(sent.bytes, bytes, "{name}");
        let sent = prepare(&scratch.file(&name, &bytes), Metadata::Keep, None).unwrap();
        assert_eq!(sent.bytes, bytes, "{name}");
        let sent = prepare_known(name.clone(), "a/b", bytes.clone(), Metadata::Keep, None).unwrap();
        assert_eq!(sent.bytes, bytes, "{name}");
    }
}

/// With the setting on a picture goes without them, by every way it can come, and all
/// that is said of it is of the clean file: its type, its size as it is shown.
#[test]
fn with_picture_metadata_removed_a_picture_goes_clean_by_every_way() {
    let scratch = Scratch::new("metadata-removed");
    for format in CLEANABLE {
        let bytes = full(format, 6);
        assert!(tells(&bytes));
        let name = format!("photo.{}", format.extensions_str()[0]);
        let clean = picture_metadata::clean(&name, None, bytes.clone()).unwrap();
        let kept = prepare_source(&in_memory(&name, "", &bytes), Metadata::Keep, None).unwrap();
        let path = scratch.file(&name, &bytes);
        let ways = [
            prepare_source(&in_memory(&name, "", &bytes), Metadata::Remove, None),
            // A name or a type that says otherwise changes nothing.
            prepare_source(
                &in_memory("notes.txt", "text/plain", &bytes),
                Metadata::Remove,
                None,
            ),
            prepare_source(&path.clone().into(), Metadata::Remove, None),
            prepare(&path, Metadata::Remove, None),
            prepare_with_progress(&path, Metadata::Remove, None, || true, |_| true, || true),
            prepare_known(
                name.clone(),
                format.to_mime_type(),
                bytes.clone(),
                Metadata::Remove,
                None,
            ),
        ];
        for sent in ways {
            let sent = sent.unwrap();
            assert!(!tells(&sent.bytes), "{format:?}");
            assert_eq!(sent.bytes, clean, "{format:?}");
            assert_eq!(sent.mime, format.to_mime_type());
            let size = |sent: &Prepared| sent.picture.as_ref().map(|p| (p.width, p.height));
            assert!(size(&sent).is_some());
            assert_eq!(size(&sent), size(&kept), "{format:?}");
        }
    }
}

/// What cannot be cleaned is refused before it can become a plain file, by every way,
/// and the words say what to do; other files are not looked into.
#[test]
fn with_picture_metadata_removed_no_picture_goes_uncleaned() {
    let scratch = Scratch::new("metadata-refused");
    for (name, mime, bytes) in uncleanable() {
        let source = in_memory(name, mime, &bytes);
        let mut ways = vec![
            prepare_source(&source, Metadata::Remove, None),
            prepare_source_with_progress(
                &source,
                Metadata::Remove,
                None,
                || true,
                |_| true,
                || true,
            ),
            prepare_known(name.to_owned(), mime, bytes.clone(), Metadata::Remove, None),
        ];
        // A file on the disk has no type but what its name says.
        if name != "by its type" {
            let path = scratch.file(name, &bytes);
            ways.push(prepare(&path, Metadata::Remove, None));
            let looked = can_be_cleaned(&path, None, || true, |_| true, || true);
            assert_eq!(looked, Err(NotReady::Metadata(name.to_owned())));
        }
        for refused in ways {
            let refused = refused.err().expect(name);
            assert_eq!(refused, NotReady::Metadata(name.to_owned()));
            assert_eq!(
                refused.told(),
                format!(
                    "Not sent, its metadata could not be removed: {name}. Turn off \
                     Remove picture metadata to send it as it is"
                )
            );
        }
        assert_eq!(
            bytes_can_be_cleaned(&source),
            Err(NotReady::Metadata(name.to_owned()))
        );
    }
    // A video holds the place it was taken at too: it is no picture, and goes as it is.
    for (name, mime, bytes) in [
        (
            "notes.txt",
            "text/plain",
            &b"BM is no picture, nor is GPS"[..],
        ),
        (
            "clip.mp4",
            "video/mp4",
            b"\0\0\0\x14ftypisom\0\0\0\0isom GPS",
        ),
    ] {
        let source = in_memory(name, mime, bytes);
        let sent = prepare_source(&source, Metadata::Remove, None).unwrap();
        assert_eq!(sent.bytes, bytes);
        assert_eq!(bytes_can_be_cleaned(&source), Ok(()));
    }
}

/// The blurred preview and the small version are of the picture that goes: turned as
/// it is shown, and not larger than it.
#[test]
fn the_small_version_of_a_cleaned_picture_is_turned_as_the_picture_is() {
    let mut photo = Vec::new();
    crate::images::demo_picture(1200, 900)
        .write_to(&mut Cursor::new(&mut photo), ImageFormat::Jpeg)
        .unwrap();
    // The camera's block, from a picture that has one: it is turned by a quarter.
    let turned = full(ImageFormat::Jpeg, 6);
    let at = turned
        .windows(6)
        .position(|part| part == b"Exif\0\0")
        .unwrap()
        - 4;
    let length = usize::from(u16::from_be_bytes([turned[at + 2], turned[at + 3]]));
    photo.splice(2..2, turned[at..at + 2 + length].iter().copied());
    let sent = prepare_bytes(
        "photo.jpg".into(),
        "image/jpeg",
        &photo,
        None,
        None,
        Metadata::Remove,
        None,
    )
    .unwrap();
    assert!(tells(&photo) && !tells(&sent.bytes));
    assert!(sent.bytes.len() < photo.len());
    let picture = sent.picture.unwrap();
    assert_eq!((picture.width, picture.height), (900, 1200));
    let small = picture.thumbnail.unwrap();
    assert!(small.width < small.height);
    assert!(!tells(&small.bytes));
    assert!(picture.blurhash.is_some());
}
