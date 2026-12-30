use std::io::{Cursor, Read};

use futures::executor::block_on;
use matrix_sdk_base::crypto::AttachmentDecryptor;

use super::{MAX_MOOV, SLICE, gather, read_movie};
use crate::files::PickedFile;
use crate::matrix::big_upload::tests::{FakeIo, big_mov, copy, decrypted, noise, picked};
use crate::movie::tests::iphone_mov;
use crate::movie::{self, Movie};
use crate::picture_metadata::{self, Metadata};
use crate::upload;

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
