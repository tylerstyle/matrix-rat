use std::time::Duration;

use super::mp4_name;
use crate::files::Source;
use crate::images::{BlurHash, MAX_DECODE_SIDE};
use crate::picture_metadata::Metadata;
use crate::upload::file_type::{BY_EXTENSION, mime_type};
use crate::upload::tests::{Scratch, png};
use crate::upload::{THUMBNAIL, prepare_source};

#[test]
fn video_meta_validation_enforces_bounds_and_fails_open() {
    use std::sync::Arc;

    use crate::files::{BrowserThumbnail, VideoMeta};

    let jpeg: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10].into();
    let valid = VideoMeta {
        width: 1920,
        height: 1080,
        duration: Some(Duration::from_millis(5_400)),
        thumbnail: Some(BrowserThumbnail {
            width: 800,
            height: 450,
            mime: "image/jpeg",
            bytes: jpeg.clone(),
            blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        }),
    };
    let src = Source::Bytes {
        name: "holiday.mp4".to_owned(),
        mime: "video/mp4".to_owned(),
        data: b"\x00\x00\x00\x18ftypmp42".as_slice().into(),
        video: Some(valid.clone()),
        small: None,
    };
    // Privacy: Debug prints no raw bytes or filenames.
    assert_eq!(format!("{src:?}"), "Bytes(12 bytes)");
    let meta_dbg = format!("{valid:?}");
    assert!(meta_dbg.contains("bytes_len: 6"), "{meta_dbg}");
    assert!(!meta_dbg.contains("255"), "{meta_dbg}");
    assert!(!meta_dbg.contains("LEHV"), "{meta_dbg}");

    let prep = prepare_source(&src, Metadata::Keep, None).unwrap();
    assert_eq!(prep.mime, "video/mp4");
    let vid = prep.video.expect("validated video metadata");
    assert_eq!((vid.width, vid.height), (1920, 1080));
    assert_eq!(vid.duration, Some(Duration::from_millis(5_400)));
    assert!(vid.blurhash.is_some());
    let thumb = vid.thumbnail.expect("poster thumbnail");
    assert_eq!((thumb.width, thumb.height), (800, 450));
    assert_eq!(thumb.mime, "image/jpeg");
    assert_eq!(thumb.bytes, &*jpeg);

    // Zero or oversized video dimensions drop metadata cleanly (fail-open).
    for (w, h) in [(0, 480), (640, 0), (MAX_DECODE_SIDE + 1, 720)] {
        let bad = Source::Bytes {
            name: "bad.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            data: b"fake".as_slice().into(),
            video: Some(VideoMeta {
                width: w,
                height: h,
                duration: Some(Duration::from_secs(2)),
                thumbnail: valid.thumbnail.clone(),
            }),
            small: None,
        };
        assert!(
            prepare_source(&bad, Metadata::Keep, None)
                .unwrap()
                .video
                .is_none()
        );
    }

    // Oversized thumbnail dims/bytes or non-JPEG magic drops only the thumbnail;
    // out-of-range duration drops only duration.
    let bad_thumb = Source::Bytes {
        name: "clip.webm".to_owned(),
        mime: "video/webm".to_owned(),
        data: b"webm".as_slice().into(),
        video: Some(VideoMeta {
            width: 1280,
            height: 720,
            duration: Some(Duration::from_secs(400_000)),
            thumbnail: Some(BrowserThumbnail {
                width: THUMBNAIL.0 + 1,
                height: 450,
                mime: "image/jpeg",
                bytes: jpeg.clone(),
                blurhash: None,
            }),
        }),
        small: None,
    };
    let prep = prepare_source(&bad_thumb, Metadata::Keep, None).unwrap();
    let vid = prep.video.expect("video dims still kept");
    assert_eq!(vid.duration, None);
    assert!(vid.thumbnail.is_none());

    let bad_magic = Source::Bytes {
        name: "clip.webm".to_owned(),
        mime: "video/webm".to_owned(),
        data: b"webm".as_slice().into(),
        video: Some(VideoMeta {
            width: 640,
            height: 360,
            duration: Some(Duration::ZERO),
            thumbnail: Some(BrowserThumbnail {
                width: 640,
                height: 360,
                mime: "image/jpeg",
                bytes: b"<html>not jpeg</html>".as_slice().into(),
                blurhash: None,
            }),
        }),
        small: None,
    };
    let prep = prepare_source(&bad_magic, Metadata::Keep, None).unwrap();
    let vid = prep.video.expect("video dims still kept");
    assert_eq!(vid.duration, None);
    assert!(vid.thumbnail.is_none());

    // A real still image mislabelled as video/mp4 ignores video metadata.
    let spoofed = Source::Bytes {
        name: "photo.mp4".to_owned(),
        mime: "video/mp4".to_owned(),
        data: png(16, 16).into(),
        video: Some(valid),
        small: None,
    };
    let prep = prepare_source(&spoofed, Metadata::Keep, None).unwrap();
    assert_eq!(prep.mime, "image/png");
    assert!(prep.picture.is_some());
    assert!(prep.video.is_none());
}

#[test]
fn an_iphone_mov_goes_as_mp4_without_re_encoding() {
    use crate::files::VideoMeta;
    use crate::movie::tests::{iphone_mov, quicktime_mov};

    // From the browser's picker (as from the Files app on an iPhone): the brand is
    // rewritten, the rest of the file is the same, and it is called .mp4.
    let original = iphone_mov(b"hvc1", true);
    let picked = Source::Bytes {
        name: "IMG_0042.MOV".to_owned(),
        mime: "video/quicktime".to_owned(),
        data: original.clone().into(),
        video: None,
        small: None,
    };
    let prep = prepare_source(&picked, Metadata::Keep, None).unwrap();
    assert_eq!(prep.mime, "video/mp4");
    assert_eq!(prep.name, "IMG_0042.mp4");
    assert_eq!(prep.bytes.len(), original.len());
    assert_eq!(&prep.bytes[8..12], b"mp42");
    assert_eq!(prep.bytes[20..], original[20..]);
    // Its size (turned upright) and length, read from the file.
    let video = prep.video.expect("read from the file");
    assert_eq!((video.width, video.height), (1080, 1920));
    assert_eq!(video.duration, Some(Duration::from_millis(7500)));
    assert!(video.thumbnail.is_none());

    // The browser's own reading of the video wins.
    let with_meta = Source::Bytes {
        name: "clip.mov".to_owned(),
        mime: "video/quicktime".to_owned(),
        data: original.clone().into(),
        video: Some(VideoMeta {
            width: 720,
            height: 1280,
            duration: Some(Duration::from_secs(9)),
            thumbnail: None,
        }),
        small: None,
    };
    let prep = prepare_source(&with_meta, Metadata::Keep, None).unwrap();
    assert_eq!(prep.name, "clip.mp4");
    let video = prep.video.unwrap();
    assert_eq!(
        (video.width, video.height, video.duration),
        (720, 1280, Some(Duration::from_secs(9)))
    );

    // ProRes stays QuickTime, under its own name.
    let prores = Source::Bytes {
        name: "master.mov".to_owned(),
        mime: "video/quicktime".to_owned(),
        data: iphone_mov(b"apcn", false).into(),
        video: None,
        small: None,
    };
    let prep = prepare_source(&prores, Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/quicktime", "master.mov")
    );
    assert_eq!(&prep.bytes[8..12], b"qt  ");

    // So does H.264 with sound an MP4 does not hold (a camera's PCM): untouched.
    let pcm = quicktime_mov(b"avc1", &[b"sowt"], false);
    let camera = Source::Bytes {
        name: "camera.mov".to_owned(),
        mime: "video/quicktime".to_owned(),
        data: pcm.clone().into(),
        video: None,
        small: None,
    };
    let prep = prepare_source(&camera, Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/quicktime", "camera.mov")
    );
    assert_eq!(prep.bytes, pcm);
    assert!(prep.video.is_some());

    // Something called .mov that is no movie goes as it is.
    let fake = Source::Bytes {
        name: "notes.mov".to_owned(),
        mime: String::new(),
        data: b"not a movie at all".as_slice().into(),
        video: None,
        small: None,
    };
    let prep = prepare_source(&fake, Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/quicktime", "notes.mov")
    );
    assert!(prep.video.is_none());
}

#[test]
fn a_mov_name_becomes_mp4() {
    for (name, renamed) in [
        ("IMG_1.MOV", "IMG_1.mp4"),
        ("a.b.mov", "a.b.mp4"),
        ("clip.qt", "clip.mp4"),
        ("clip.QT", "clip.mp4"),
        ("clip.mp4", "clip.mp4"),
        ("movie", "movie"),
        // Only the ending: a hidden file's name, kept.
        (".mov", ".mov"),
        (".QT", ".QT"),
    ] {
        assert_eq!(mp4_name(name.to_owned()), renamed);
    }
}

#[test]
fn a_qt_file_goes_as_a_mov_does() {
    use crate::movie::tests::iphone_mov;

    // Searched by halving: the table must stay in order.
    assert!(BY_EXTENSION.is_sorted_by_key(|(extension, _)| *extension));
    assert_eq!(mime_type("old.qt", b"", None), "video/quicktime");
    assert_eq!(mime_type("OLD.QT", b"", None), "video/quicktime");
    // From the terminal, by its path: an MP4 made of it, or QuickTime as it is.
    let scratch = Scratch::new("upload-qt");
    let h264 = scratch.file("clip.qt", &iphone_mov(b"avc1", false));
    let prep = prepare_source(&Source::Path(h264), Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/mp4", "clip.mp4")
    );
    assert_eq!(&prep.bytes[8..12], b"mp42");
    let prores = scratch.file("master.qt", &iphone_mov(b"apcn", false));
    let prep = prepare_source(&Source::Path(prores), Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/quicktime", "master.qt")
    );
}

/// An `.m4v` is an MP4 by another name: it goes as a video, with its size and
/// length, as an `.mp4` does (and keeps its name).
#[test]
fn an_m4v_file_goes_as_a_video() {
    use crate::movie::tests::iphone_mov;

    assert_eq!(mime_type("clip.m4v", b"", None), "video/mp4");
    assert_eq!(mime_type("CLIP.M4V", b"", None), "video/mp4");
    let scratch = Scratch::new("upload-m4v");
    let h264 = scratch.file("clip.m4v", &iphone_mov(b"avc1", false));
    let prep = prepare_source(&Source::Path(h264), Metadata::Keep, None).unwrap();
    assert_eq!(
        (prep.mime.as_str(), prep.name.as_str()),
        ("video/mp4", "clip.m4v")
    );
    assert!(prep.video.is_some());
    // Picked in a browser that says nothing of its type.
    let picked = Source::Bytes {
        name: "clip.m4v".to_owned(),
        mime: String::new(),
        data: iphone_mov(b"avc1", false).into(),
        video: None,
        small: None,
    };
    let prep = prepare_source(&picked, Metadata::Keep, None).unwrap();
    assert_eq!(prep.mime, "video/mp4");
    assert!(prep.video.is_some());
}

#[test]
fn a_length_the_browser_could_not_tell_is_the_files() {
    use std::sync::Arc;

    use crate::files::{BrowserThumbnail, VideoMeta};
    use crate::movie::tests::iphone_mov;

    let jpeg: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10].into();
    let meta = |duration| VideoMeta {
        width: 720,
        height: 1280,
        duration,
        thumbnail: Some(BrowserThumbnail {
            width: 338,
            height: 600,
            mime: "image/jpeg",
            bytes: jpeg.clone(),
            blurhash: None,
        }),
    };
    let picked = |data: Vec<u8>, duration| Source::Bytes {
        name: "IMG_0042.MOV".to_owned(),
        mime: "video/quicktime".to_owned(),
        data: data.into(),
        video: Some(meta(duration)),
        small: None,
    };
    // The browser's size and small picture, the file's length (7.5 s).
    let prep = prepare_source(
        &picked(iphone_mov(b"hvc1", true), None),
        Metadata::Keep,
        None,
    )
    .unwrap();
    let video = prep.video.unwrap();
    assert_eq!(
        (video.width, video.height, video.duration),
        (720, 1280, Some(Duration::from_millis(7500)))
    );
    assert_eq!(
        video.thumbnail.map(|small| small.bytes),
        Some(jpeg.to_vec())
    );
    // A length the browser told wins.
    let told = Some(Duration::from_secs(9));
    let prep = prepare_source(
        &picked(iphone_mov(b"hvc1", true), told),
        Metadata::Keep,
        None,
    )
    .unwrap();
    assert_eq!(prep.video.unwrap().duration, told);
    // A file whose length is not to be read: none.
    let prep =
        prepare_source(&picked(b"not a movie".to_vec(), None), Metadata::Keep, None).unwrap();
    let video = prep.video.unwrap();
    assert_eq!((video.width, video.duration), (720, None));
}
