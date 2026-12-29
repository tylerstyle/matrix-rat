use std::io::Cursor;

use futures::executor::block_on;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk_base::crypto::AttachmentDecryptor;

use super::*;
use crate::matrix::outbox::Outbox;
use crate::movie::tests::{bx, iphone_mov};

/// A big file's bytes in memory, read and gathered as the browser does it, with
/// what it was asked.
#[derive(Default)]
struct FakeIo {
    file: Vec<u8>,
    out: Vec<u8>,
    /// The slices read: where and how long.
    reads: Vec<(u64, usize)>,
    /// The parts kept: their lengths (`None` for the rest of the file).
    parts: Vec<Option<usize>>,
    /// Answers to give to uploads, in turn.
    answers: Vec<Result<OwnedMxcUri, UploadError>>,
    /// The uploads asked for: their type and length.
    uploads: Vec<(String, usize)>,
    /// The session's token at each upload.
    tokens: Vec<Option<String>>,
}

impl FakeIo {
    fn of(file: &[u8]) -> Self {
        Self {
            file: file.to_vec(),
            ..Self::default()
        }
    }
}

impl Io for FakeIo {
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
        self.reads.push((at, len));
        let at = at as usize;
        let bytes = self.file.get(at..at + len).ok_or("past its end")?;
        into.clear();
        into.extend_from_slice(bytes);
        Ok(())
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.parts.push(Some(bytes.len()));
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn keep_rest(&mut self, at: u64) -> Result<(), String> {
        self.parts.push(None);
        let rest = self.file[at as usize..].to_vec();
        self.out.extend_from_slice(&rest);
        Ok(())
    }

    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError> {
        self.uploads.push((content_type.to_owned(), self.out.len()));
        self.tokens.push(client.access_token());
        let total = self.out.len() as u64;
        progress(total / 2, total);
        progress(total, total);
        self.answers.remove(0)
    }
}

/// Bytes that are no particular file.
fn noise(len: usize) -> Vec<u8> {
    (0..len).map(|n| (n * 7919 % 251) as u8).collect()
}

fn picked(name: &str, mime: &str, bytes: &[u8]) -> PickedFile {
    PickedFile::from_bytes(name, mime, bytes.to_vec())
}

fn copy(keys: &MediaEncryptionInfo) -> MediaEncryptionInfo {
    MediaEncryptionInfo {
        encryption_info: keys.encryption_info.clone(),
        hashes: keys.hashes.clone(),
    }
}

/// Decrypts what went out with what the message says of it, as anyone's app does:
/// the SDK's decryptor, which checks the hash over all of it at the end.
fn decrypted(out: &[u8], keys: MediaEncryptionInfo) -> Vec<u8> {
    let mut input = Cursor::new(out);
    let mut reader = AttachmentDecryptor::new(&mut input, keys).unwrap();
    let mut plain = Vec::new();
    reader.read_to_end(&mut plain).unwrap();
    plain
}

/// An iPhone's QuickTime video with `media` bytes of video data: `ftyp`, `wide`,
/// `mdat`, then `moov` at the end, as the camera writes it.
fn big_mov(media: usize) -> Vec<u8> {
    let small = iphone_mov(b"hvc1", true);
    // `ftyp` (20 bytes), `wide` (8), `mdat` (72), then `moov`.
    let mut file = small[..28].to_vec();
    file.extend_from_slice(&bx(b"mdat", &noise(media)));
    file.extend_from_slice(&small[100..]);
    assert_eq!(&small[104..108], b"moov");
    file
}

/// Encrypted slice by slice, the file decrypts back whole and its hash is right,
/// whatever the length of the file (the counter runs on across the slices); each
/// byte is read once, a slice at a time.
#[test]
fn a_file_encrypted_in_slices_decrypts_back_whole() {
    for len in [
        0,
        1,
        15,
        16,
        17,
        SLICE - 1,
        SLICE,
        SLICE + 1,
        2 * SLICE + 12_345,
    ] {
        let file = noise(len);
        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(
            &mut io,
            &picked("data.bin", "", &file),
            Metadata::Keep,
            true,
        ))
        .unwrap();
        assert_eq!(io.out.len(), len, "{len}");
        // The key is random, so n encrypted bytes equal the plain ones by chance once in
        // 256^n: for one byte in 256 runs. Only from a whole AES block on (odds 2^-128)
        // does a match say the file went out as it is.
        if len >= 16 {
            assert_ne!(io.out, file, "{len}: not encrypted");
        }
        assert_eq!(gathered.size, len as u64);
        assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), file, "{len}");
        assert!(io.reads.iter().all(|(_, read)| *read <= SLICE), "{len}");
        assert_eq!(io.reads.iter().map(|(_, read)| read).sum::<usize>(), len);
        assert!(io.parts.iter().all(|part| part.is_some_and(|n| n <= SLICE)));
    }
}

#[test]
fn gather_preserves_picture_dimensions_and_small_thumbnail_for_spilled_photos() {
    let full = crate::upload::tests::png(1600, 1200);
    let thumb_bytes = crate::upload::tests::png(320, 240);
    let small = crate::files::BrowserThumbnail {
        bytes: thumb_bytes.into(),
        mime: "image/png",
        width: 320,
        height: 240,
        blurhash: crate::images::BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
    };
    let file = PickedFile::from_bytes("photo.png", "image/png", full.clone()).with_small(small);
    let mut io = FakeIo::of(&full);
    let gathered = block_on(gather(&mut io, &file, Metadata::Keep, false)).unwrap();
    let pic = gathered
        .big
        .picture
        .expect("spilled <= BIG_FILE photo keeps picture metadata");
    assert_eq!((pic.width, pic.height), (1600, 1200));
    assert_eq!(
        pic.thumbnail.as_ref().map(|t| (t.width, t.height, t.mime)),
        Some((320, 240, "image/png"))
    );
    assert!(pic.blurhash.is_some());
}

#[test]
fn message_type_sends_unparseable_spilled_heic_under_big_file_as_image_without_dimensions() {
    let mut heic_head = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".to_vec();
    let mime = crate::upload::big_file_type("IMG_0001.heic", "image/heic", &heic_head);
    let size = 6 * 1000 * 1000;
    let big = crate::upload::big_file(
        "IMG_0001.heic".to_owned(),
        mime,
        size,
        &mut heic_head,
        None,
        None,
        None,
    );
    let source = MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/heic"));
    match message_type(&big, size, source, None, None) {
        MessageType::Image(img) => {
            let info = img.info.as_deref().expect("image info present");
            assert_eq!(info.mimetype.as_deref(), Some("image/heic"));
            assert_eq!(info.size, UInt::new(size));
            assert_eq!(info.width, None);
            assert_eq!(info.height, None);
        }
        other => {
            panic!("expected MessageType::Image for spilled <= BIG_FILE HEIC, got {other:?}")
        }
    }
}

/// What goes out is what the SDK's encryption makes of the file in one go with the
/// same key: the slices change nothing of it. (AES-CTR is its own inverse, so the
/// SDK's decryptor run over the plain file, short of its end where it would check
/// the hash, encrypts it.) A changed slice no longer decrypts.
#[test]
fn slices_encrypt_as_the_sdk_does_in_one_go() {
    let file = noise(3 * SLICE + 99);
    let mut io = FakeIo::of(&file);
    let keys = block_on(gather(
        &mut io,
        &picked("x", "", &file),
        Metadata::Keep,
        true,
    ))
    .unwrap()
    .keys
    .unwrap();
    let mut plain = Cursor::new(file.clone());
    let mut one_go = AttachmentDecryptor::new(&mut plain, copy(&keys)).unwrap();
    let mut whole = vec![0; file.len()];
    one_go.read_exact(&mut whole).unwrap();
    assert_eq!(whole, io.out);
    // The hash covers every slice.
    let mut tampered = io.out.clone();
    tampered[SLICE + 5] ^= 1;
    let mut input = Cursor::new(tampered);
    let mut reader = AttachmentDecryptor::new(&mut input, keys).unwrap();
    assert!(reader.read_to_end(&mut Vec::new()).is_err());
}

/// In a room that is not encrypted nothing of the file is read but its first
/// slice (for its type): the file goes as it is.
#[test]
fn an_unencrypted_room_gets_the_file_as_it_is() {
    let file = noise(2 * SLICE + 7);
    let mut io = FakeIo::of(&file);
    let gathered = block_on(gather(
        &mut io,
        &picked("data.bin", "", &file),
        Metadata::Keep,
        false,
    ))
    .unwrap();
    assert!(gathered.keys.is_none());
    assert_eq!(io.reads, [(0, SLICE)]);
    assert_eq!(io.parts, [None]);
    assert_eq!(io.out, file);
    assert_eq!(gathered.big.mime, "application/octet-stream");
    assert_eq!(gathered.big.name, "data.bin");
}

/// With the setting on a picture that waited as a picked file goes without its metadata,
/// encrypted or not: read once, a slice at a time, and what is said of it is of the
/// clean file. Nothing of the original is kept to go out.
#[test]
fn a_picked_picture_goes_without_its_metadata() {
    use crate::picture_metadata::tests::{full, tells};

    // Longer than a slice when it is clean, too.
    let mut large = Vec::new();
    image::RgbImage::from_pixel(1000, 900, image::Rgb([9, 90, 200]))
        .write_to(&mut Cursor::new(&mut large), image::ImageFormat::Bmp)
        .unwrap();
    large.extend_from_slice(b"SECRET tail");
    for (name, file, shown) in [
        ("photo.jpg", full(image::ImageFormat::Jpeg, 6), None),
        // A name and a type that say otherwise change nothing.
        ("IMG_1.heic", full(image::ImageFormat::Jpeg, 6), None),
        ("large.bmp", large, Some((1000, 900))),
    ] {
        assert!(tells(&file));
        let clean = picture_metadata::clean(name, None, file.clone()).unwrap();
        let given = picked(name, "application/octet-stream", &file);

        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Remove, false)).unwrap();
        assert_eq!(io.out, clean, "{name}");
        assert!(!tells(&io.out));
        assert_eq!(gathered.size, clean.len() as u64);
        assert!(gathered.big.is_image);
        assert_ne!(gathered.big.mime, "application/octet-stream");
        let picture = gathered.big.picture.as_ref().unwrap();
        if let Some(shown) = shown {
            assert_eq!((picture.width, picture.height), shown);
        }
        assert!(io.reads.iter().all(|(_, read)| *read <= SLICE), "{name}");
        assert_eq!(
            io.reads.iter().map(|(_, read)| read).sum::<usize>(),
            file.len()
        );

        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Remove, true)).unwrap();
        assert_eq!(gathered.size, clean.len() as u64);
        assert_eq!(io.out.len(), clean.len());
        assert!(io.parts.iter().all(|part| part.is_some_and(|n| n <= SLICE)));
        assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), clean, "{name}");

        // The setting off: to the byte.
        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Keep, false)).unwrap();
        assert_eq!(io.out, file, "{name}");
        assert_eq!(gathered.size, file.len() as u64);
    }
}

/// With the setting on a picked picture that cannot be cleaned does not go, nor one the
/// browser never holds whole: nothing is kept to go out. Any other file goes as it is.
#[test]
fn a_picked_picture_that_cannot_be_cleaned_does_not_go() {
    for encrypted in [true, false] {
        for (name, mime, file) in crate::upload::tests::uncleanable() {
            let mut io = FakeIo::of(&file);
            let given = picked(name, mime, &file);
            let refused = block_on(gather(&mut io, &given, Metadata::Remove, encrypted));
            let why = upload::picture_stays(upload::METADATA_STAYS);
            assert_eq!(refused.err(), Some(why), "{name}");
            assert!(io.parts.is_empty(), "{name}");
        }
        // Larger than what is held whole: refused after its first slice.
        let mut huge = crate::picture_metadata::tests::full(image::ImageFormat::Jpeg, 6);
        huge.resize(usize::try_from(crate::files::BIG_FILE).unwrap() + 1, 0);
        let mut io = FakeIo::of(&huge);
        let given = picked("huge.jpg", "image/jpeg", &huge);
        let refused = block_on(gather(&mut io, &given, Metadata::Remove, encrypted));
        let why = upload::picture_stays(&upload::too_large_to_clean());
        assert_eq!(refused.err(), Some(why));
        assert_eq!(io.reads, [(0, SLICE)]);
        assert!(io.parts.is_empty());

        let file = big_mov(SLICE);
        let given = picked("clip.mov", "video/quicktime", &file);
        let sent = |metadata| {
            let mut io = FakeIo::of(&file);
            let gathered = block_on(gather(&mut io, &given, metadata, false)).unwrap();
            (io.out, gathered.size, gathered.big.mime)
        };
        assert!(sent(Metadata::Remove) == sent(Metadata::Keep));
    }
}

/// An iPhone's QuickTime video goes as an MP4: its brand rewritten in its first
/// slice (and nowhere else), its name `.mp4`, its size from its `moov` box at the
/// end, read a box header at a time and then whole; encrypted or not.
#[test]
fn a_big_quicktime_video_goes_as_an_mp4_rewritten_in_its_first_slice() {
    let file = big_mov(2 * SLICE + SLICE / 2);
    let mut expected = file.clone();
    assert!(movie::quicktime_to_mp4(&mut expected));
    let given = picked("IMG_0042.MOV", "video/quicktime", &file);

    let mut io = FakeIo::of(&file);
    let gathered = block_on(gather(&mut io, &given, Metadata::Keep, true)).unwrap();
    assert_eq!(gathered.big.name, "IMG_0042.mp4");
    assert_eq!(gathered.big.mime, "video/mp4");
    let video = gathered.big.video.as_ref().unwrap();
    assert_eq!((video.width, video.height), (1080, 1920));
    assert_eq!(video.duration, Some(std::time::Duration::from_millis(7500)));
    assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), expected);
    // The first slice, the headers of `wide`, `mdat` and `moov`, the body of `moov`,
    // then the slices after the first: never the video data but to send it.
    assert_eq!(io.reads[0], (0, SLICE));
    assert!(io.reads[1..4].iter().all(|(_, len)| *len == 16));
    let moov = (file.len() - (iphone_mov(b"hvc1", true).len() - 100)) as u64;
    assert_eq!(io.reads[3].0, moov);
    assert_eq!(io.reads[4].0, moov + 8);
    assert_eq!(io.reads[5], (SLICE as u64, SLICE));

    let mut io = FakeIo::of(&file);
    let gathered = block_on(gather(&mut io, &given, Metadata::Keep, false)).unwrap();
    assert!(gathered.keys.is_none() && gathered.big.rewritten);
    assert_eq!(io.parts, [Some(SLICE), None]);
    assert_eq!(io.out, expected);
}

/// What the browser found of a big video (its size and a poster frame) goes in its
/// message; its length comes from its boxes when the browser found none.
#[test]
fn what_the_browser_found_of_a_big_video_goes_with_it() {
    use crate::files::{BrowserThumbnail, VideoMeta};

    let file = big_mov(SLICE);
    let poster = BrowserThumbnail {
        width: 320,
        height: 568,
        mime: "image/jpeg",
        bytes: [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3].as_slice().into(),
        blurhash: None,
    };
    let given = picked("IMG_0043.MOV", "video/quicktime", &file).with_video(VideoMeta {
        width: 720,
        height: 1280,
        duration: None,
        thumbnail: Some(poster),
    });
    let mut io = FakeIo::of(&file);
    let gathered = block_on(gather(&mut io, &given, Metadata::Keep, true)).unwrap();
    let video = gathered.big.video.unwrap();
    assert_eq!((video.width, video.height), (720, 1280));
    assert_eq!(video.duration, Some(std::time::Duration::from_millis(7500)));
    let small = video.thumbnail.expect("the poster");
    assert_eq!(
        (small.width, small.height, small.mime),
        (320, 568, "image/jpeg")
    );
}

/// A video's boxes read a few bytes at a time say what they say read whole, for a
/// `moov` at the end or at the start; a file that does not add up is no movie, and
/// nothing panics on it.
#[test]
fn a_movie_read_in_slices_is_the_movie_read_whole() {
    let at_end = big_mov(5000);
    let small = iphone_mov(b"avc1", false);
    // `moov` right after `ftyp`, as a streaming MP4 has it.
    let mut at_start = small[..20].to_vec();
    at_start.extend_from_slice(&small[100..]);
    at_start.extend_from_slice(&small[20..100]);
    for file in [&at_end, &small, &at_start] {
        let whole = Movie::read(file);
        assert!(whole.is_some());
        let mut io = FakeIo::of(file);
        let head = &file[..file.len().min(SLICE)];
        assert_eq!(
            block_on(read_movie(&mut io, head, file.len() as u64)),
            whole
        );
    }
    for end in (0..at_end.len()).step_by(97) {
        let cut = &at_end[..end];
        let mut io = FakeIo::of(cut);
        let movie = block_on(read_movie(&mut io, cut, cut.len() as u64));
        assert_eq!(movie, Movie::read(cut), "{end}");
    }
    // A `moov` larger than is read: no movie, and nothing of it read.
    let mut huge = small[..28].to_vec();
    huge.extend_from_slice(&((MAX_MOOV + 9) as u32).to_be_bytes());
    huge.extend_from_slice(b"moov");
    huge.resize(huge.len() + MAX_MOOV as usize + 1, 0);
    let mut io = FakeIo::of(&huge);
    assert_eq!(
        block_on(read_movie(&mut io, &huge[..64], huge.len() as u64)),
        None
    );
    assert!(io.reads.iter().all(|(_, len)| *len <= 16));
}

/// The upload goes to the server's media API under its own path; the session is
/// given in a header, never in the address.
#[test]
fn the_upload_address_is_under_the_servers_path() {
    for (server, upload) in [
        (
            "https://example.org",
            "https://example.org/_matrix/media/v3/upload",
        ),
        (
            "https://example.org/",
            "https://example.org/_matrix/media/v3/upload",
        ),
        (
            "https://example.org/matrix/",
            "https://example.org/matrix/_matrix/media/v3/upload",
        ),
        (
            "http://127.0.0.1:6167?x=1#y",
            "http://127.0.0.1:6167/_matrix/media/v3/upload",
        ),
    ] {
        let url = upload_url(&url::Url::parse(server).unwrap()).unwrap();
        assert_eq!(url.as_str(), upload, "{server}");
    }
}

/// The server's answer: where the file is, a session it did not take, or why not in
/// a few safe words; an answer too long or not understood is no address.
#[test]
fn the_servers_answer_to_an_upload_is_read() {
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    assert_eq!(
        answer(200, r#"{"content_uri":"mxc://example.org/abc"}"#),
        Ok(OwnedMxcUri::from("mxc://example.org/abc"))
    );
    let not_understood = failed("the server's answer was not understood");
    assert_eq!(
        answer(200, r#"{"content_uri":"https://x/y"}"#),
        not_understood
    );
    assert_eq!(answer(200, "<html>"), not_understood);
    assert_eq!(answer(200, &" ".repeat(MAX_ANSWER + 1)), not_understood);
    // Too long to read, its status still counts.
    let long = " ".repeat(MAX_ANSWER + 1);
    assert_eq!(answer(401, &long), Err(UploadError::Unauthorized));
    assert_eq!(answer(413, &long), failed("too large for the server"));
    assert_eq!(answer(502, &long), failed("the server said: 502"));
    assert_eq!(answer(401, ""), Err(UploadError::Unauthorized));
    assert_eq!(answer(0, ""), failed("the server could not be reached"));
    assert_eq!(answer(413, ""), failed("too large for the server"));
    assert_eq!(
        answer(400, r#"{"errcode":"M_TOO_LARGE","error":"big"}"#),
        failed("too large for the server")
    );
    assert_eq!(answer(429, ""), failed("the server asks to slow down"));
    assert_eq!(answer(403, ""), failed("the server did not allow it"));
    assert_eq!(answer(502, "Bad gateway"), failed("the server said: 502"));
    let Err(UploadError::Failed(why)) = answer(
        500,
        &format!(
            r#"{{"errcode":"M_UNKNOWN","error":"broke\u001b[31m{}"}}"#,
            "x".repeat(300)
        ),
    ) else {
        panic!("not a failure");
    };
    assert!(
        why.starts_with("the server said: 500 M_UNKNOWN: broke"),
        "{why}"
    );
    assert!(
        !why.contains('\u{1b}') && why.chars().count() <= 120,
        "{why}"
    );
}

/// The end of the browser's upload: an answer too long to read is never copied and
/// its status still counts (a 401 renews the session, a 413 is too large); the bar
/// reaches 100% only once the server has taken the file, never for a failure.
#[test]
fn the_browsers_upload_ends_on_the_status_and_fills_its_bar_only_when_taken() {
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    let long = Some(MAX_ANSWER + 1);
    let never = || -> String { panic!("a long answer was copied") };
    let mut bars = Vec::new();
    let mut progress = |sent, total| bars.push((sent, total));
    assert_eq!(
        upload_answered(401, long, never, 10, &mut progress),
        Err(UploadError::Unauthorized)
    );
    assert_eq!(
        upload_answered(413, long, never, 10, &mut progress),
        failed("too large for the server")
    );
    assert_eq!(
        upload_answered(502, long, never, 10, &mut progress),
        failed("the server said: 502")
    );
    assert_eq!(
        upload_answered(200, long, never, 10, &mut progress),
        failed("the server's answer was not understood")
    );
    assert_eq!(
        upload_answered(0, None, never, 10, &mut progress),
        failed("the server could not be reached")
    );
    assert_eq!(
        upload_answered(413, Some(2), || "{}".to_owned(), 10, &mut progress),
        failed("too large for the server")
    );
    assert_eq!(
        upload_answered(
            200,
            Some(40),
            || r#"{"content_uri":"mxc://example.org/abc"}"#.to_owned(),
            10,
            &mut progress
        ),
        Ok(OwnedMxcUri::from("mxc://example.org/abc"))
    );
    assert_eq!(bars, [(10, 10)], "full only for the file taken");
}

/// A session the server does not take is renewed once and the upload tried again;
/// where it cannot be renewed (here: no session to renew), the upload fails saying
/// so, and is not tried again. Any other failure is said as it is.
#[tokio::test]
async fn an_upload_refused_for_its_session_is_tried_again_after_renewal_only() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_server, room) = a_room().await;
    let open = (&Door::default(), &room);
    let uri = OwnedMxcUri::from("mxc://example.org/abc");
    let mut io = FakeIo {
        answers: vec![Ok(uri.clone())],
        ..FakeIo::default()
    };
    let mut told = Vec::new();
    let done = upload_renewing(&mut io, &client, open, "video/mp4", |sent, total| {
        told.push((sent, total))
    })
    .await;
    assert_eq!(done, Ok(uri));
    assert_eq!(io.uploads, [("video/mp4".to_owned(), 0)]);
    assert_eq!(told.len(), 2);

    let mut io = FakeIo {
        answers: vec![
            Err(UploadError::Unauthorized),
            Ok(OwnedMxcUri::from("mxc://a/b")),
        ],
        ..FakeIo::default()
    };
    let done = upload_renewing(&mut io, &client, open, ENCRYPTED_TYPE, |_, _| {}).await;
    assert_eq!(done, Err(SESSION_REFUSED.to_owned()));
    assert_eq!(io.uploads.len(), 1);

    let mut io = FakeIo {
        answers: vec![Err(UploadError::Failed("too large for the server".into()))],
        ..FakeIo::default()
    };
    let done = upload_renewing(&mut io, &client, open, ENCRYPTED_TYPE, |_, _| {}).await;
    assert_eq!(done, Err("too large for the server".to_owned()));
}

/// A session the server refused is renewed with its refresh token, and the upload
/// tried again once, with the new token. Against a stand-in server here, which
/// answers the renewal (and the question of its versions).
#[tokio::test]
async fn a_renewed_session_carries_the_upload_on() {
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                // The whole request, so that closing does not cut the answer off.
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                let head_end = loop {
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
                let length = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                while request.len() < head_end + length {
                    match stream.read(&mut buffer).await {
                        Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                        _ => break,
                    }
                }
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let body = if path.ends_with("/refresh") {
                    r#"{"access_token":"renewed","refresh_token":"second"}"#
                } else {
                    r#"{"versions":["v1.11"]}"#
                };
                seen.lock().unwrap().push(path);
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let session = MatrixSession {
        meta: SessionMeta {
            user_id: "@me:example.org".try_into().unwrap(),
            device_id: "STANDIN".into(),
        },
        tokens: SessionTokens {
            access_token: "first".into(),
            refresh_token: Some("refresh".into()),
        },
    };
    client
        .restore_session(AuthSession::Matrix(session))
        .await
        .unwrap();

    let (_server, room) = a_room().await;
    let open = (&Door::default(), &room);
    let uri = OwnedMxcUri::from("mxc://example.org/renewed");
    let mut io = FakeIo {
        answers: vec![Err(UploadError::Unauthorized), Ok(uri.clone())],
        ..FakeIo::default()
    };
    let done = upload_renewing(&mut io, &client, open, ENCRYPTED_TYPE, |_, _| {}).await;
    assert_eq!(done, Ok(uri));
    assert_eq!(
        io.tokens,
        [Some("first".to_owned()), Some("renewed".to_owned())]
    );
    let asked = asked.lock().unwrap().clone();
    assert_eq!(
        asked
            .iter()
            .filter(|path| path.ends_with("/refresh"))
            .count(),
        1,
        "{asked:?}"
    );
}

/// A room to upload something for, at a server of its own.
async fn a_room() -> (crate::matrix::spaces::fake::Server, Room) {
    use crate::matrix::spaces::fake;

    let room = fake::joined(false, vec![]);
    let rooms = serde_json::json!({ "join": { "!room:localhost": room } });
    let server = fake::Server::answering(rooms, Box::new(|_| None)).await;
    let client = fake::waiting_client(&server).await;
    let room = client.get_room("!room:localhost".try_into().unwrap());
    (server, room.unwrap())
}

/// Has the first upload refused, so that the session is renewed for a second one. What
/// `happens` is told that an upload is on its way, or the renewal (`true`). Then how it ends, and
/// how many uploads and renewals there were.
async fn renewed_at(
    place: (&Door, &Room),
    happens: impl Fn(bool) + Clone + Send + Sync + 'static,
    mut waits: impl AsyncFnMut((usize, usize)),
) -> (Result<OwnedMxcUri, String>, (usize, usize)) {
    use std::cell::Cell;
    use std::time::Duration;

    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
    use serde_json::json;

    use crate::matrix::spaces::fake;

    let renews = |request: &fake::Request| request.path.ends_with("/refresh");
    let renewal = happens.clone();
    let answer = move |request: &fake::Request| {
        renews(request).then(|| {
            renewal(true);
            let tokens = json!({ "access_token": "renewed", "refresh_token": "second" });
            fake::Reply::Json(tokens.to_string())
        })
    };
    let server = fake::Server::answering(json!({}), Box::new(answer)).await;
    let client = Client::builder().homeserver_url(&server.url);
    let client = client.build().await.unwrap();
    let session = MatrixSession {
        meta: SessionMeta {
            user_id: "@me:localhost".try_into().unwrap(),
            device_id: "STANDIN".into(),
        },
        tokens: SessionTokens {
            access_token: "first".into(),
            refresh_token: Some("refresh".into()),
        },
    };
    let session = AuthSession::Matrix(session);
    client.restore_session(session).await.unwrap();

    let mut io = FakeIo {
        answers: vec![
            Err(UploadError::Unauthorized),
            Ok(OwnedMxcUri::from("mxc://localhost/renewed")),
        ],
        ..FakeIo::default()
    };
    // (Twice for each upload.)
    let told = Cell::new(0);
    let progress = |_, _| {
        told.set(told.get() + 1);
        if told.get() % 2 == 1 {
            happens(false);
        }
    };
    let so_far = || {
        let renewals = server.requests().iter().filter(|r| renews(r)).count();
        (told.get() / 2, renewals)
    };
    let mut done = std::pin::pin!(upload_renewing(
        &mut io,
        &client,
        place,
        ENCRYPTED_TYPE,
        progress
    ));
    loop {
        match tokio::time::timeout(Duration::from_millis(500), done.as_mut()).await {
            Ok(done) => return (done, so_far()),
            Err(_) => waits(so_far()).await,
        }
    }
}

/// The page is frozen while the first upload is on its way, and again while the session is
/// renewed: nothing goes on before it has its place again, and nothing is lost.
#[tokio::test]
async fn an_upload_is_neither_renewed_nor_begun_again_behind_the_write_fence() {
    let (_server, room) = a_room().await;
    let fence = tokio::sync::watch::Sender::new(false);
    let door = Door::behind(&fence);
    let freezes = fence.clone();
    let mut waited = Vec::new();
    let (done, all) = renewed_at(
        (&door, &room),
        move |_| {
            freezes.send_replace(true);
        },
        async |so_far| {
            waited.push(so_far);
            fence.send_replace(false);
        },
    )
    .await;
    assert_eq!(waited, [(1, 0), (1, 1)]);
    assert_eq!(done, Ok(OwnedMxcUri::from("mxc://localhost/renewed")));
    assert_eq!(all, (2, 1));
}

/// Nothing is uploaded for a room that the user has left, and no session is renewed for it.
#[tokio::test]
async fn an_upload_does_not_go_on_for_a_room_that_was_left_meanwhile() {
    use crate::matrix::left::LeftRooms;

    for (left_at, all) in [(None, (0, 0)), (Some(false), (1, 0)), (Some(true), (1, 1))] {
        let (_server, room) = a_room().await;
        let left = LeftRooms::default();
        let door = Door::knowing(left.clone());
        let id = room.room_id().to_owned();
        if left_at.is_none() {
            left.mark(&id);
        }
        let leaves = move |renewal| {
            if left_at == Some(renewal) {
                left.mark(&id);
            }
        };
        let (done, came_to) = renewed_at((&door, &room), leaves, async |so_far| {
            panic!("it waits: {so_far:?}")
        })
        .await;
        let why = "you are not in this room any more";
        assert_eq!(done, Err(why.to_owned()), "{left_at:?}");
        assert_eq!(came_to, all, "{left_at:?}");
    }
}

/// Each upload's step decides what a cancel does, whichever of the task and the
/// cancel comes first: before the message is handed to the send queue the upload
/// stops and nothing is sent (its task queues nothing and says nothing more); while
/// it is being handed over, the task answers once it is in the queue (sent) or could
/// not be (not sent); once queued, the answer is that it was sent.
#[test]
fn a_cancel_stops_an_upload_only_before_its_message_is_queued() {
    let uploading = Control::default();
    assert_eq!(uploading.cancel(), Some(false));
    assert!(!uploading.begin_queueing(), "queued after a cancel");
    assert_eq!(uploading.end(Err("cancelled".into())), None);

    let crossed = Control::default();
    assert!(crossed.begin_queueing());
    assert_eq!(crossed.cancel(), None);
    assert_eq!(
        crossed.end(Ok(())),
        Some(BigUploadState::Cancelled { sent: true })
    );
    assert_eq!(crossed.step(), Step::Ended);

    let refused = Control::default();
    assert!(refused.begin_queueing());
    assert_eq!(refused.cancel(), None);
    assert_eq!(
        refused.end(Err("the message about it could not be queued".into())),
        Some(BigUploadState::Cancelled { sent: false })
    );

    let queued = Control::default();
    assert!(queued.begin_queueing());
    assert_eq!(queued.end(Ok(())), Some(BigUploadState::Sent));
    assert_eq!(queued.step(), Step::Queued);
    assert_eq!(queued.cancel(), Some(true));

    let failed = Control::default();
    assert_eq!(
        failed.end(Err("too large for the server".into())),
        Some(BigUploadState::Failed("too large for the server".into()))
    );
    assert_eq!(failed.cancel(), Some(false));
}

/// A big file is not uploaded, encrypted or not, while nobody says whether the room it is for
/// is encrypted; and its upload does not wait for that for ever.
#[tokio::test]
async fn no_big_file_goes_to_a_room_that_nobody_can_say_is_not_encrypted() {
    use std::time::Duration;

    use matrix_sdk::ruma::room_id;
    use matrix_sdk_ui::timeline::RoomExt as _;
    use serde_json::json;

    use crate::matrix::spaces::fake;

    const ASKS: &str = "/state/m.room.encryption";
    let error = |status, code: &str| {
        fake::Reply::Status(status, format!(r#"{{"errcode":"{code}","error":"no"}}"#))
    };
    let unknown = "the room could not be asked whether it is encrypted";
    for (answer, ends) in [
        (
            fake::Reply::Never,
            BigUploadState::Failed(unknown.to_owned()),
        ),
        (
            error(500, "M_UNKNOWN"),
            BigUploadState::Failed(unknown.to_owned()),
        ),
        (error(404, "M_NOT_FOUND"), BigUploadState::Sent),
    ] {
        let opening = AtomicBool::new(true);
        let server = fake::Server::answering(
            json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                if path.contains(ASKS) {
                    // (The SDK asks, too, as the room opens, which waits for an answer.)
                    match opening.swap(false, Ordering::SeqCst) {
                        true => Some(error(500, "M_UNKNOWN")),
                        false => Some(answer.clone()),
                    }
                } else if fake::asks_for_the_limit(request) {
                    Some(fake::Reply::Json(fake::UPLOADS.into()))
                } else if path.contains("/upload") {
                    let uri = r#"{"content_uri":"mxc://localhost/big"}"#;
                    Some(fake::Reply::Json(uri.into()))
                } else if path.contains("/send/") {
                    Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
                } else {
                    None
                }
            }),
        )
        .await;
        let client = fake::impatient_client(&server, Duration::from_secs(600)).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let timeline = Arc::new(room.timeline().await.unwrap());
        let asked = |what: &str| {
            let requests = server.requests();
            requests.iter().filter(|r| r.path.contains(what)).count()
        };
        let (events, mut told) = crate::matrix::matrix_event_channel();
        let lanes = Lanes::new(events.clone(), Outbox::nobody(), Default::default());
        let mut uploads = BigUploads::new(client, events);
        let file = Started {
            upload: 1,
            attempt: 1,
            file: picked("a.bin", "", &noise(5_000)),
            caption: None,
            thread: None,
            reply_to: None,
            metadata: Metadata::Keep,
        };
        uploads.start(file, timeline, lanes, Door::default()).await;
        let end = async {
            loop {
                let event = told.recv().await.expect("the worker goes on");
                if let MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) = event {
                    match state {
                        BigUploadState::Encrypting => panic!("it is not said to be"),
                        BigUploadState::Uploading { .. } => {}
                        end => return end,
                    }
                }
            }
        };
        let end = tokio::time::timeout(Duration::from_secs(20), end)
            .await
            .unwrap_or_else(|_| panic!("waited for ever: {ends:?}"));
        assert_eq!(end, ends);
        let uploaded = usize::from(ends == BigUploadState::Sent);
        assert_eq!(asked("/media/v3/upload"), uploaded, "{ends:?}");
        assert_eq!(asked(ASKS), 2, "{ends:?}");
    }
}

/// The worker answers every cancel once: an upload on its way is stopped (its task
/// ends) and nothing was sent; one whose message was queued before the cancel came
/// was sent, and is not stopped; one not known (never started, or failed and
/// forgotten) sent nothing; one being queued is left to its task to answer.
#[tokio::test]
async fn the_worker_answers_a_cancel_with_whether_the_file_was_sent() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client, events);
    /// Set when the task holding it ends (an abort drops it).
    struct Ends(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    // An upload at `step`, whose task waits for ever: whether it ended.
    fn add(
        uploads: &mut BigUploads,
        upload: u64,
        step: Step,
    ) -> Arc<std::sync::atomic::AtomicBool> {
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ends = Ends(Arc::clone(&ended));
        let task = uploads.tasks.spawn(async move {
            let _ends = ends;
            std::future::pending::<()>().await;
        });
        let control = Arc::new(Control::default());
        if let Ok(mut now) = control.0.lock() {
            *now = step;
        }
        uploads.running.insert(
            upload,
            Running {
                attempt: 2,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        ended
    }
    let mut answer = || match answers.try_recv() {
        Ok(MatrixEvent::BigUpload(update)) => Some((update.upload, update.state)),
        _ => None,
    };
    let (events, _) = crate::matrix::matrix_event_channel();
    let lanes = Lanes::new(events, Outbox::nobody(), Default::default());
    let on_its_way = add(&mut uploads, 1, Step::Uploading);
    let queued = add(&mut uploads, 2, Step::Queued);
    add(&mut uploads, 3, Step::Queueing { cancel: false });

    uploads.cancel(1, &lanes).await;
    assert_eq!(
        answer(),
        Some((1, BigUploadState::Cancelled { sent: false }))
    );
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(
        on_its_way.load(std::sync::atomic::Ordering::SeqCst),
        "the upload went on"
    );
    assert!(!uploads.running.contains_key(&1));

    uploads.cancel(2, &lanes).await;
    assert_eq!(
        answer(),
        Some((2, BigUploadState::Cancelled { sent: true }))
    );
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!queued.load(std::sync::atomic::Ordering::SeqCst));

    uploads.cancel(9, &lanes).await;
    assert_eq!(
        answer(),
        Some((9, BigUploadState::Cancelled { sent: false }))
    );

    uploads.cancel(3, &lanes).await;
    assert_eq!(answer(), None, "its task answers");
    assert_eq!(
        uploads.running[&3].control.step(),
        Step::Queueing { cancel: true }
    );
    uploads.stop().await;
}

/// At the end of the session, an upload whose message is in the send queue already
/// is no longer noted as under way, also where its task had not removed the note yet
/// (it is stopped there): the send queue sends it, and the next start must not tell
/// it as not sent. One still uploading stays noted. Before, a task stopped between
/// the two left the note, and the file was told as not sent (attached again, it went
/// twice).
#[tokio::test]
async fn an_upload_in_the_send_queue_is_not_told_as_cut_off_after_the_session_ends() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    for (upload, step) in [(1, Step::Queued), (2, Step::Uploading)] {
        let task = uploads.tasks.spawn(std::future::pending::<()>());
        let control = Arc::new(Control::default());
        if let Ok(mut now) = control.0.lock() {
            *now = step;
        }
        uploads.running.insert(
            upload,
            Running {
                attempt: 1,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        uploads
            .under_way
            .note(Noted {
                upload,
                room_id: "!room:localhost".into(),
                name: format!("{upload}.mp4"),
                size: 1,
                waiting: false,
                handed: false,
            })
            .await;
    }
    uploads.stop().await;
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["2.mp4"]);
}

/// A note whose write was cut short (its task stopped at the end of a session while
/// the browser's store read before writing; here, as the fence holds it back) is
/// written whole when the end of the session forgets the upload again: one whose
/// message is in the send queue is not told as cut off at the next start. Before,
/// that forget found nothing left to change, and wrote nothing.
#[tokio::test]
async fn a_note_whose_write_the_end_of_a_session_cut_short_is_written_whole() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(false));
    uploads.set_write_fence(Arc::clone(&fence));
    uploads
        .under_way
        .note(Noted {
            upload: 1,
            room_id: "!room:localhost".into(),
            name: "1.mp4".into(),
            size: 1,
            waiting: false,
            handed: false,
        })
        .await;
    // The task's forget, gone from memory but not from the store.
    fence.store(true, Ordering::SeqCst);
    uploads.under_way.forget(1).await;
    fence.store(false, Ordering::SeqCst);
    let in_store: Vec<String> = read_note(&client, UNDER_WAY)
        .await
        .0
        .into_iter()
        .map(|noted| noted.name)
        .collect();
    assert_eq!(in_store, ["1.mp4"]);
    // Its message is in the send queue.
    let control = Arc::new(Control::default());
    assert!(control.begin_queueing());
    assert_eq!(control.end(Ok(())), Some(BigUploadState::Sent));
    let task = uploads.tasks.spawn(std::future::pending::<()>());
    uploads.running.insert(
        1,
        Running {
            attempt: 1,
            task,
            control,
            rest: Rest::of(1),
        },
    );
    uploads.stop().await;
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, Vec::<String>::new());
}

/// At the end of the session, an upload whose message is being handed to the send
/// queue is given a moment to learn whether it is in it: one that is no longer
/// noted as under way. One that takes longer than the wait is stopped and stays
/// noted, and the end of the session waits no longer than that. Before, one being
/// handed over was stopped at once and stayed noted: told as not sent at the next
/// start, though the send queue sent it (attached again, it went twice).
#[tokio::test(start_paused = true)]
async fn an_upload_being_handed_to_the_send_queue_is_waited_for_at_the_end_of_the_session() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let mut controls = Vec::new();
    for upload in [1, 2] {
        let task = uploads.tasks.spawn(std::future::pending::<()>());
        let control = Arc::new(Control::default());
        assert!(control.begin_queueing());
        controls.push(Arc::clone(&control));
        uploads.running.insert(
            upload,
            Running {
                attempt: 1,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        uploads
            .under_way
            .note(Noted {
                upload,
                room_id: "!room:localhost".into(),
                name: format!("{upload}.mp4"),
                size: 1,
                waiting: false,
                handed: false,
            })
            .await;
    }
    // The first is in the send queue a moment later; the second never learns.
    let first = Arc::clone(&controls[0]);
    let _queued = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(first.end(Ok(())), Some(BigUploadState::Sent));
    });
    let begun = tokio::time::Instant::now();
    uploads.stop().await;
    assert!(begun.elapsed() < QUEUEING_WAIT + std::time::Duration::from_millis(100));
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["2.mp4"]);
}

/// The message says what the SDK's would: the name as its body, or with a caption
/// the caption as its body and the name as its file name; the type, the size, a
/// video's size, length and poster. A big picture goes as a file.
#[test]
fn the_message_about_a_big_file_says_what_the_sdks_would() {
    use crate::images::BlurHash;

    let source = MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/big"));
    let video = BigFile {
        name: "clip.mp4".into(),
        mime: "video/mp4".into(),
        is_image: false,
        picture: None,
        video: Some(upload::Video {
            width: 1920,
            height: 1080,
            duration: Some(std::time::Duration::from_secs(90)),
            thumbnail: None,
            blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        }),
        rewritten: false,
    };
    let poster = {
        let mut info = ThumbnailInfo::new();
        info.width = Some(800u32.into());
        Some((
            MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/poster")),
            Box::new(info),
        ))
    };
    let caption = TextMessageEventContent::plain("our holiday");
    let json =
        |message: MessageType| serde_json::to_value(RoomMessageEventContent::new(message)).unwrap();
    let sent = json(message_type(
        &video,
        75_000_000,
        source.clone(),
        Some(caption),
        poster,
    ));
    assert_eq!(sent["msgtype"], "m.video");
    assert_eq!(sent["body"], "our holiday");
    assert_eq!(sent["filename"], "clip.mp4");
    assert_eq!(sent["url"], "mxc://example.org/big");
    assert_eq!(sent["info"]["mimetype"], "video/mp4");
    assert_eq!(sent["info"]["size"], 75_000_000);
    assert_eq!(
        (sent["info"]["w"].clone(), sent["info"]["h"].clone()),
        (1920.into(), 1080.into())
    );
    assert_eq!(sent["info"]["duration"], 90_000);
    assert_eq!(sent["info"]["thumbnail_url"], "mxc://example.org/poster");
    assert_eq!(
        sent["info"]["xyz.amorgan.blurhash"],
        "LEHV6nWB2yk8pyo0adR*.7kCMdnj"
    );

    let mut file = video;
    file.name = "huge.png".into();
    file.mime = "image/png".into();
    file.video = None;
    let sent = json(message_type(&file, 60_000_000, source.clone(), None, None));
    assert_eq!(sent["msgtype"], "m.file");
    assert_eq!(sent["body"], "huge.png");
    assert!(sent.get("filename").is_none());
    assert_eq!(sent["info"]["mimetype"], "image/png");
    assert!(sent["info"].get("xyz.amorgan.blurhash").is_none());

    // A <= BIG_FILE photo spilled into big_upload keeps `m.image` with dimensions and thumbnail.
    let spilled_photo = BigFile {
        name: "holiday.png".into(),
        mime: "image/png".into(),
        is_image: true,
        picture: Some(crate::upload::Picture {
            width: 1600,
            height: 1200,
            thumbnail: None,
            blurhash: BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
        }),
        video: None,
        rewritten: false,
    };
    let sent = json(message_type(
        &spilled_photo,
        5_000_000,
        source.clone(),
        None,
        Some((
            MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/small")),
            Box::new(ThumbnailInfo::new()),
        )),
    ));
    assert_eq!(sent["msgtype"], "m.image");
    assert_eq!(sent["body"], "holiday.png");
    assert_eq!(sent["info"]["mimetype"], "image/png");
    assert_eq!(sent["info"]["size"], 5_000_000);
    assert_eq!(
        (sent["info"]["w"].clone(), sent["info"]["h"].clone()),
        (1600.into(), 1200.into())
    );
    assert_eq!(sent["info"]["thumbnail_url"], "mxc://example.org/small");
    assert_eq!(
        sent["info"]["xyz.amorgan.blurhash"],
        "LlMF%n00%#MwS|WCWEM{R*bbWBbH"
    );

    file.mime = "audio/flac".into();
    let sent = json(message_type(&file, 60_000_000, source, None, None));
    assert_eq!(sent["msgtype"], "m.audio");
    assert_eq!(sent["info"]["size"], 60_000_000);
}

/// What is said of a big upload in the log or a `Debug` print holds nothing of the
/// user's: no room, no name, no caption, no reason (which may be the server's).
#[test]
fn big_uploads_print_nothing_private() {
    let start = BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 3,
        attempt: 2,
        room_id: "!secret-room:example.org".into(),
        file: picked("secret-holiday.mov", "video/secret", &[1, 2, 3]),
        caption: Some(Outgoing::Text {
            plain: "secret caption".into(),
            html: None,
            mentions: None,
        }),
        reply_to: Some("$secret-event".into()),
    };
    assert_eq!(
        format!("{start:?}"),
        "Start(upload 3, attempt 2, 3 bytes, caption: true, reply: true)"
    );
    let failed = BigUploadUpdate {
        upload: 3,
        attempt: 2,
        state: BigUploadState::Failed("the server said: secret words".into()),
    };
    let shown = format!("{failed:?}");
    assert!(!shown.contains("secret"), "{shown}");
    assert_eq!(
        format!("{:?}", BigUploadState::Uploading { sent: 5, total: 10 }),
        "Uploading(5/10)"
    );
    let cut = Interrupted {
        room_id: "!secret-room:example.org".into(),
        name: "secret-holiday.mov".into(),
        size: 3,
        waiting: false,
        maybe_sent: false,
    };
    assert_eq!(format!("{cut:?}"), "Interrupted(3 bytes)");
}

/// What is told of an upload cut off names its file as it is shown anywhere: its
/// own name only, without control characters, of a bounded length, "file" if it has
/// none. Before, the name was told as the browser gave it, path and all.
#[tokio::test]
async fn a_cut_off_upload_is_told_under_a_clean_name() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let noted = |upload: u64, name: String| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name,
        size: 5,
        waiting: false,
        handed: false,
    };
    // As an earlier version noted them.
    let all = [
        noted(1, "../../dir/clip\u{7}.pdf".into()),
        noted(2, " .. ".into()),
        noted(3, "x".repeat(500)),
    ];
    client
        .state_store()
        .set_custom_value(UNDER_WAY, encode(&all, 0))
        .await
        .unwrap();
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told[..2], ["clip.pdf", "file"]);
    assert_eq!(crate::text::width(&told[2]), MAX_NOTED_NAME);
    assert!(told[2].ends_with('…'), "{}", told[2]);
}

/// A name of few columns but many bytes (characters that take no room) is noted
/// within a bound in bytes too; and of a note too long to be read whole, what fits
/// is read. Before, such a name was noted whole (tens of kilobytes for one file),
/// and a note past the bytes read was told as nothing at all.
#[tokio::test]
async fn a_note_too_long_is_read_as_far_as_it_fits_and_names_are_bounded_in_bytes() {
    let wide = format!("a{}.mp4", "\u{200b}".repeat(10_000));
    let name = noted_name(&wide);
    assert!(name.len() <= MAX_NOTED_NAME_BYTES, "{}", name.len());
    assert!(name.starts_with('a') && name.ends_with('…'));

    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    // Forty notes of 3000 bytes each, as something else could have written them.
    let all: Vec<Noted> = (0..40)
        .map(|upload| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name: format!("{upload}-{}", "x".repeat(3000)),
            size: 1,
            waiting: false,
            handed: false,
        })
        .collect();
    let bytes = encode(&all, 0);
    assert!(bytes.len() > MAX_NOTE_BYTES);
    client
        .state_store()
        .set_custom_value(UNDER_WAY, bytes)
        .await
        .unwrap();
    let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
    assert!((20..=21).contains(&told.len()), "{}", told.len());
    // Those past what was read are counted.
    assert_eq!(told.len() + more, 40);
    assert!(told[0].name.starts_with("0-x"), "{}", told[0].name);
    assert!(
        told.iter()
            .all(|cut| crate::text::width(&cut.name) == MAX_NOTED_NAME)
    );
}

/// A file waiting its turn behind an upload is noted as under way, so that a page
/// closed before it goes has it told at the next start, by its clean name; one that
/// went on, or was put away, is forgotten. Before, only the upload that ran was
/// noted: those waiting behind it were lost without a word.
#[tokio::test]
async fn a_file_waiting_its_turn_is_told_at_the_next_start() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let uploads = BigUploads::new(client.clone(), events);
    let waiting = |upload: u64, name: &str, size: u64| WaitingFile {
        upload,
        name: name.to_owned(),
        size,
    };
    uploads
        .note_waiting(
            "!room:localhost",
            vec![
                waiting(2, "../next\u{7}.mp4", 9),
                waiting((1 << 62) + 1, "photo.png", 3),
            ],
        )
        .await;
    uploads
        .note_waiting("!room:localhost", vec![waiting(3, "gone.mp4", 4)])
        .await;
    uploads.forget_waiting(&[3]).await;
    assert_eq!(
        uploads.noted(),
        [
            (2, "next.mp4".to_owned()),
            ((1 << 62) + 1, "photo.png".to_owned())
        ]
    );
    let told: Vec<(String, u64, bool)> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| (cut.name, cut.size, cut.waiting))
        .collect();
    assert_eq!(
        told,
        [
            ("next.mp4".to_owned(), 9, true),
            ("photo.png".to_owned(), 3, true)
        ]
    );

    // A note that does not say whether it waited was of an upload that started.
    uploads.told().await;
    client
        .state_store()
        .set_custom_value(
            UNDER_WAY,
            br#"{"upload":1,"room_id":"!room:localhost","name":"film.mp4","size":5}"#.to_vec(),
        )
        .await
        .unwrap();
    let (told, _) = take_interrupted(&client, &AtomicBool::default()).await;
    assert_eq!(
        (told[0].name.as_str(), told[0].waiting),
        ("film.mp4", false)
    );
}

/// Past the most notes kept, the oldest file waiting its turn makes room, never an
/// upload that started: that one is the most worth naming after a closed page. With
/// only started ones noted, a new note is not taken. Each one left out is counted,
/// and the next start has the count (one that ends meanwhile is counted no more).
/// Before, the oldest note of all went, which was the upload under way, and the
/// next start told fewer files than were lost, as if that were all.
#[tokio::test]
async fn waiting_notes_make_room_first_and_those_left_out_are_counted() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let note = |upload: u64, waiting: bool| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name: format!("{upload}.mp4"),
        size: 1,
        waiting,
        handed: false,
    };
    let under_way = UnderWay::new(client.clone());
    let numbers = |under_way: &UnderWay| -> Vec<u64> {
        under_way
            .noted
            .try_lock()
            .map(|notes| notes.all.iter().map(|noted| noted.upload).collect())
            .unwrap_or_default()
    };
    // The upload under way first, two files waiting, then more uploads up to the most.
    under_way.note(note(1, false)).await;
    under_way.note_all(vec![note(2, true), note(3, true)]).await;
    for upload in 4..=MAX_NOTED as u64 {
        under_way.note(note(upload, false)).await;
    }
    assert_eq!(numbers(&under_way).len(), MAX_NOTED);
    under_way.note(note(100, false)).await;
    under_way.note(note(101, true)).await;
    let noted = numbers(&under_way);
    assert_eq!(noted.len(), MAX_NOTED);
    assert_eq!(noted[0], 1, "the upload under way stays");
    assert!(!noted.contains(&2) && !noted.contains(&3), "{noted:?}");
    assert!(noted.contains(&100) && noted.contains(&101), "{noted:?}");

    // Only started ones: nothing makes room, the new one is not noted.
    under_way.forget(101).await;
    under_way.note(note(102, false)).await;
    under_way.note(note(103, true)).await;
    under_way.note(note(104, false)).await;
    let noted = numbers(&under_way);
    assert_eq!(noted.len(), MAX_NOTED);
    assert_eq!(noted[0], 1);
    assert!(noted.contains(&102), "{noted:?}");
    assert!(!noted.contains(&103) && !noted.contains(&104), "{noted:?}");

    // Left out: 2, 3, 103 and 104. One of them is put away, and is counted no more.
    under_way.forget(3).await;
    let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
    assert_eq!(told.len(), MAX_NOTED);
    assert_eq!(told[0].name, "1.mp4");
    assert_eq!(more, 3);
}

/// While the worker's write fence is up (a frozen page, or one another took the
/// session from), the note of uploads under way is not written, nor taken from the
/// store at a start; once it is down, the next write has them all. Before, the note
/// was written whatever the fence said, over that of the page that had the session.
#[tokio::test]
async fn the_note_of_uploads_is_not_written_while_the_write_fence_is_up() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(true));
    uploads.set_write_fence(Arc::clone(&fence));
    let waiting = |upload: u64, name: &str| WaitingFile {
        upload,
        name: name.to_owned(),
        size: 1,
    };
    uploads
        .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
        .await;
    let store = client.state_store();
    assert_eq!(store.get_custom_value(UNDER_WAY).await.unwrap(), None);

    fence.store(false, Ordering::SeqCst);
    uploads
        .note_waiting("!room:localhost", vec![waiting(2, "two.png")])
        .await;
    // Taken at a start while the fence is up: nothing, and the note stays.
    assert!(
        take_interrupted(&client, &AtomicBool::new(true))
            .await
            .0
            .is_empty()
    );
    let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(names, ["one.png", "two.png"]);
}

/// Uploads a page cut off are kept until the app has told of them: a page closed
/// before that has them told at the next start, with those cut off since; once
/// told, they are not told again. Before, they were removed from the store as the
/// session started, and a page closed before its rooms were listed (when they are
/// told) lost them without a word.
#[tokio::test]
async fn uploads_cut_off_are_kept_until_they_are_told() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let uploads = BigUploads::new(client.clone(), events);
    let note = |upload: u64, name: &str| Noted {
        upload,
        room_id: "!room:localhost".into(),
        name: name.to_owned(),
        size: 1,
        waiting: false,
        handed: false,
    };
    let store = client.state_store();
    let names = || async {
        take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect::<Vec<String>>()
    };
    store
        .set_custom_value(UNDER_WAY, encode(&[note(1, "one.mp4")], 0))
        .await
        .unwrap();
    assert_eq!(names().await, ["one.mp4"]);
    // The page closed before they were told: told at the next start.
    assert_eq!(names().await, ["one.mp4"]);
    // Another cut off since (numbers start again with each page).
    store
        .set_custom_value(UNDER_WAY, encode(&[note(1, "two.mp4")], 0))
        .await
        .unwrap();
    assert_eq!(names().await, ["one.mp4", "two.mp4"]);
    uploads.told().await;
    assert!(names().await.is_empty());
}

/// After a pause the app says which uploads are still under way: only those stay
/// noted (a forget the paused worker dropped leaves no note behind), and the note is
/// written even where that changes nothing (a write the fence held back is made up).
/// A file noted again keeps its place.
#[tokio::test]
async fn after_a_pause_only_the_uploads_the_app_still_has_stay_noted() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (events, _answers) = crate::matrix::matrix_event_channel();
    let mut uploads = BigUploads::new(client.clone(), events);
    let fence = Arc::new(AtomicBool::new(false));
    uploads.set_write_fence(Arc::clone(&fence));
    let waiting = |upload: u64, name: &str| WaitingFile {
        upload,
        name: name.to_owned(),
        size: 1,
    };
    uploads
        .note_waiting(
            "!room:localhost",
            vec![waiting(1, "one.png"), waiting(2, "two.png")],
        )
        .await;
    // Frozen: the forget of 2 never comes, nor is 3's note written.
    fence.store(true, Ordering::SeqCst);
    uploads
        .note_waiting("!room:localhost", vec![waiting(3, "three.png")])
        .await;
    fence.store(false, Ordering::SeqCst);
    let in_store = || async {
        read_note(&client, UNDER_WAY)
            .await
            .0
            .into_iter()
            .map(|noted| noted.name)
            .collect::<Vec<String>>()
    };
    assert_eq!(in_store().await, ["one.png", "two.png"]);
    // All of them are still under way: nothing changes, and the note is written all
    // the same, 3's with it.
    uploads.keep(&[1, 2, 3]).await;
    assert_eq!(in_store().await, ["one.png", "two.png", "three.png"]);
    // Told again on resume: 1 keeps its place.
    uploads
        .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
        .await;
    uploads.keep(&[1, 3]).await;
    assert_eq!(
        uploads.noted(),
        [(1, "one.png".to_owned()), (3, "three.png".to_owned())]
    );
    let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(names, ["one.png", "three.png"]);
}

/// A big file sent through the worker into an encrypted room arrives as the SDK's
/// own would: one message with an `EncryptedFile` that another session of ours
/// (made before the send, so the room's key reaches it) downloads and decrypts back
/// to the same bytes, the hash over all slices checked. Natively the bytes are in
/// memory and the SDK uploads them ([`MemoryIo`]); the slices, the keys and the
/// message are those of the browser's way.
///
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test
/// big_upload -- --ignored` against `scripts/dev-homeserver.sh`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_big_file_sent_in_slices_is_decrypted_by_another_session() {
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::room::MessagesOptions;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::{
        AnySyncMessageLikeEvent, AnySyncTimelineEvent, InitialStateEvent, SyncMessageLikeEvent,
    };

    use super::super::{MatrixCmd, spawn};
    use crate::paths::Paths;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let run = std::process::id();

    // The other session first: its keys are on the server before the file is sent.
    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    other
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("big upload reader")
        .send()
        .await
        .unwrap();
    other.sync_once(SyncSettings::default()).await.unwrap();
    let mut create = CreateRoom::new();
    create.name = Some(format!("big upload {run}"));
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_id = other
        .create_room(create)
        .await
        .unwrap()
        .room_id()
        .to_owned();

    let root = std::env::temp_dir().join(format!("matrix-rat-big-upload-{run}"));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let name = format!("big-{run}.bin");
    let bytes = noise(2 * SLICE + 54_321);
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let sending = async {
        let mut started = false;
        let mut seen = Vec::new();
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms)
                    if !started && rooms.iter().any(|room| room.id == room_id.as_str()) =>
                {
                    started = true;
                    handle.send(MatrixCmd::OpenRoom {
                        room_id: room_id.to_string(),
                        generation: 1,
                    });
                    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
                        metadata: Metadata::Keep,
                        upload: 1,
                        attempt: 1,
                        room_id: room_id.to_string(),
                        file: picked(&name, "", &bytes),
                        caption: None,
                        reply_to: None,
                    }));
                }
                MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) => match state {
                    BigUploadState::Sent => return seen,
                    BigUploadState::Failed(why) => panic!("not sent: {why}"),
                    going => seen.push(going),
                },
                _ => {}
            }
        }
    };
    let seen = tokio::time::timeout(Duration::from_secs(90), sending)
        .await
        .expect("timed out sending the big file");
    assert_eq!(seen.first(), Some(&BigUploadState::Encrypting));
    assert!(
        seen.iter()
            .any(|state| matches!(state, BigUploadState::Uploading { .. })),
        "{seen:?}"
    );

    // The other session reads it.
    let reading = async {
        loop {
            other.sync_once(SyncSettings::default()).await.unwrap();
            let room = other.get_room(&room_id).expect("the room");
            let found = room.messages(MessagesOptions::backward()).await.unwrap();
            for event in found.chunk {
                let Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                    SyncMessageLikeEvent::Original(message),
                ))) = event.raw().deserialize()
                else {
                    continue;
                };
                let MessageType::File(file) = message.content.msgtype else {
                    continue;
                };
                if file.body != name {
                    continue;
                }
                return file;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let file = tokio::time::timeout(Duration::from_secs(60), reading)
        .await
        .expect("the other session never read the message");
    assert!(matches!(file.source, MediaSource::Encrypted(_)));
    assert_eq!(
        file.info.as_ref().and_then(|info| info.size),
        UInt::new(bytes.len() as u64)
    );
    let request = MediaRequestParameters {
        source: file.source.clone(),
        format: MediaFormat::File,
    };
    let fetched = other
        .media()
        .get_media_content(&request, false)
        .await
        .unwrap();
    assert!(fetched == bytes, "the file came back different");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    if let Some(room) = other.get_room(&room_id) {
        let _ = room.leave().await;
    }
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
