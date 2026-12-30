use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo};
use matrix_sdk::ruma::UInt;
use matrix_sdk_ui::timeline::AttachmentSource;

use super::{attachment, caption_content, ready};
use crate::files::Source;
use crate::images::BlurHash;
use crate::matrix::upload::{OutgoingFile, VoiceMeta};
use crate::picture_metadata::Metadata;
use crate::upload::{self, Prepared};

/// `len` bytes that begin as an Ogg file does. Not a real sound: nothing plays it.
fn ogg(len: usize) -> Vec<u8> {
    b"OggS"
        .iter()
        .copied()
        .chain(std::iter::repeat(7))
        .take(len)
        .collect()
}

#[test]
fn the_kind_of_message_follows_the_type() {
    let prepared = |name: &str, mime: &str, picture| Prepared {
        name: name.to_owned(),
        bytes: vec![1, 2, 3],
        mime: mime.to_owned(),
        picture,
        video: None,
    };
    let (source, mime, config) = attachment(
        prepared(
            "cat.png",
            "image/png",
            Some(upload::Picture {
                width: 1600,
                height: 900,
                thumbnail: Some(upload::Thumbnail {
                    bytes: vec![9; 10],
                    mime: "image/jpeg",
                    width: 800,
                    height: 450,
                }),
                blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            }),
        ),
        None,
    )
    .unwrap();
    assert_eq!(mime, mime::IMAGE_PNG);
    assert!(matches!(
        source,
        AttachmentSource::Data { ref filename, ref bytes } if filename == "cat.png" && bytes.len() == 3
    ));
    let Some(AttachmentInfo::Image(info)) = config.info else {
        panic!("not a picture");
    };
    assert_eq!(
        (info.width, info.height, info.size),
        (UInt::new(1600), UInt::new(900), UInt::new(3))
    );
    assert_eq!(
        info.blurhash.as_deref(),
        Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj")
    );
    let thumbnail = config.thumbnail.unwrap();
    assert_eq!(thumbnail.content_type, mime::IMAGE_JPEG);
    assert_eq!(u64::from(thumbnail.size), 10);

    // A picture this app cannot read still goes out as one, without a size in pixels.
    let (_, _, config) = attachment(prepared("drawing.svg", "image/svg+xml", None), None).unwrap();
    assert!(matches!(
        config.info,
        Some(AttachmentInfo::Image(BaseImageInfo {
            width: None,
            size: Some(_),
            ..
        }))
    ));
    for (mime, check) in [
        (
            "video/mp4",
            (|info| matches!(info, AttachmentInfo::Video(_))) as fn(&AttachmentInfo) -> bool,
        ),
        // A sound that was only attached is no voice message, and says nothing
        // about its length.
        ("audio/ogg", |info| {
            matches!(
                info,
                AttachmentInfo::Audio(BaseAudioInfo {
                    duration: None,
                    waveform: None,
                    size: Some(_),
                })
            )
        }),
        ("application/pdf", |info| {
            matches!(info, AttachmentInfo::File(BaseFileInfo { size: Some(_) }))
        }),
        ("text/plain", |info| matches!(info, AttachmentInfo::File(_))),
    ] {
        let (_, _, config) = attachment(prepared("x", mime, None), None).unwrap();
        assert!(check(config.info.as_ref().unwrap()), "{mime}");
    }
}

/// The blurred preview is content, as the picture is. In an encrypted room it goes out
/// inside the encrypted event: no request says it where the server could read it, not
/// the uploads and not the event. In a room without encryption the event says it, and
/// the uploads still do not.
#[tokio::test]
async fn a_blurred_preview_is_sent_in_the_event_and_nowhere_else() {
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::room::message::MessageType;
    use matrix_sdk_ui::timeline::RoomExt as _;
    use serde_json::{Value, json};

    use crate::matrix::spaces::fake;

    const ROOM: &str = "!pictures:localhost";
    // Letters and digits alone, which are written the same in JSON and an address.
    const HASH: &str = "LABCDEFGHIJKLMNOPQRSTUVWXYZ0";

    for encrypted in [false, true] {
        let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
        let state = encrypted
            .then(|| fake::state("m.room.encryption", "", encryption.clone()))
            .into_iter()
            .collect();
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, state) } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                let answer = if request.method == "POST" && path.contains("/media/") {
                    json!({ "content_uri": "mxc://localhost/uploaded" })
                } else if path.ends_with("/media/config") {
                    json!({ "m.upload.size": 1_000_000 })
                } else if request.method == "PUT" && path.contains("/send/") {
                    json!({ "event_id": "$sent" })
                } else if path.ends_with("/members") {
                    json!({ "chunk": [] })
                } else if path.contains("/state/m.room.encryption") {
                    if !encrypted {
                        let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                        return Some(fake::Reply::Status(404, none.to_string()));
                    }
                    encryption.clone()
                } else {
                    return None;
                };
                Some(fake::Reply::Json(answer.to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        let timeline = crate::matrix::direct::Door::default()
            .open_timeline(|| room.timeline_builder())
            .await
            .unwrap();
        let photo = Prepared {
            name: "photo.png".to_owned(),
            bytes: vec![1, 2, 3],
            mime: "image/png".to_owned(),
            picture: Some(upload::Picture {
                width: 1600,
                height: 1200,
                thumbnail: Some(upload::Thumbnail {
                    bytes: vec![9; 10],
                    mime: "image/jpeg",
                    width: 800,
                    height: 600,
                }),
                blurhash: Some(BlurHash::parse(HASH).unwrap()),
            }),
            video: None,
        };
        let (source, mime, config) = attachment(photo, None).unwrap();
        timeline
            .send_attachment(source, mime, config)
            .use_send_queue()
            .await
            .unwrap();
        let is_event =
            |request: &fake::Request| request.method == "PUT" && request.path.contains("/send/");
        let sent = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(sent) = server.requests().into_iter().find(is_event) {
                    return sent;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the picture's event goes out within 30 s");

        // The picture and its small version went up before.
        let requests = server.requests();
        let uploads = requests
            .iter()
            .filter(|request| request.method == "POST" && request.path.contains("/media/"))
            .count();
        assert_eq!(uploads, 2);
        let says_it = |request: &fake::Request| {
            [&request.path, &request.query, &request.body]
                .iter()
                .any(|part| part.contains(HASH))
        };
        let saying: Vec<&str> = requests
            .iter()
            .filter(|request| says_it(request))
            .map(|request| request.path.as_str())
            .collect();
        let content: Value = serde_json::from_str(&sent.body).unwrap();
        if encrypted {
            assert!(sent.path.contains("/m.room.encrypted/"), "{}", sent.path);
            assert!(content["ciphertext"].is_string());
            assert_eq!(saying, Vec::<&str>::new());
        } else {
            assert!(sent.path.contains("/m.room.message/"), "{}", sent.path);
            assert_eq!(content["info"]["xyz.amorgan.blurhash"], HASH);
            assert_eq!(saying, [sent.path.as_str()]);
        }
        // It is in the event either way, as we see it ourselves.
        let ours = timeline.items().await;
        let ours = ours
            .iter()
            .rev()
            .find_map(|item| item.as_event()?.content().as_message())
            .expect("our message");
        let MessageType::Image(ours) = ours.msgtype() else {
            panic!("not a picture");
        };
        let info = ours.info.as_ref().unwrap();
        assert_eq!(info.blurhash.as_deref(), Some(HASH));
    }
}

#[test]
fn video_source_populates_base_video_info_and_thumbnail_and_fails_open() {
    use crate::files::{BrowserThumbnail, VideoMeta};

    let poster_bytes: Arc<[u8]> = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46].into();
    let with_poster: OutgoingFile = Source::Bytes {
        name: "videos/../clip.webm".to_owned(),
        mime: "video/webm".to_owned(),
        data: b"\x1a\x45\xdf\xa3fake-webm".as_slice().into(),
        video: Some(VideoMeta {
            width: 1280,
            height: 720,
            duration: Some(Duration::from_millis(3_500)),
            thumbnail: Some(BrowserThumbnail {
                width: 800,
                height: 450,
                mime: "image/jpeg",
                bytes: poster_bytes.clone(),
                blurhash: None,
            }),
        }),
        small: None,
    }
    .into();
    let (told, source, mime, config) = ready(with_poster, Metadata::Keep, None).unwrap();
    assert_eq!(told, "clip.webm");
    assert_eq!(mime, "video/webm");
    assert!(matches!(
        source,
        AttachmentSource::Data { ref filename, ref bytes }
            if filename == "clip.webm" && bytes.len() == 13
    ));
    let Some(AttachmentInfo::Video(info)) = config.info else {
        panic!("expected AttachmentInfo::Video");
    };
    assert_eq!(info.width, UInt::new(1280));
    assert_eq!(info.height, UInt::new(720));
    assert_eq!(info.duration, Some(Duration::from_millis(3_500)));
    assert_eq!(info.size, UInt::new(13));
    let thumb = config.thumbnail.expect("video poster thumbnail");
    assert_eq!(thumb.content_type, mime::IMAGE_JPEG);
    assert_eq!(u64::from(thumb.width), 800);
    assert_eq!(u64::from(thumb.height), 450);
    assert_eq!(u64::from(thumb.size), poster_bytes.len() as u64);
    assert_eq!(thumb.data, &*poster_bytes);

    // Fail-open: without extracted VideoMeta (e.g. unsupported codec / timeout),
    // the video still uploads cleanly with size only and no thumbnail.
    let fail_open: OutgoingFile = Source::Bytes {
        name: "corrupt.mp4".to_owned(),
        mime: "video/mp4".to_owned(),
        data: b"not-a-valid-mp4".as_slice().into(),
        video: None,
        small: None,
    }
    .into();
    let (told, _, mime, config) = ready(fail_open, Metadata::Keep, None).unwrap();
    assert_eq!(told, "corrupt.mp4");
    assert_eq!(mime, "video/mp4");
    let Some(AttachmentInfo::Video(info)) = config.info else {
        panic!("expected AttachmentInfo::Video");
    };
    assert_eq!(info.width, None);
    assert_eq!(info.height, None);
    assert_eq!(info.duration, None);
    assert_eq!(info.size, UInt::new(15));
    assert!(config.thumbnail.is_none());
}

#[test]
fn a_file_with_voice_details_goes_out_as_a_voice_message() {
    // As the recorder leaves it: a name of its own, and a type guessed from that.
    let recorded = |mime: &str| Prepared {
        name: "voice-0123456789abcdef.bin".to_owned(),
        bytes: ogg(40),
        mime: mime.to_owned(),
        picture: None,
        video: None,
    };
    let voice = VoiceMeta {
        duration: Duration::from_millis(12_340),
        waveform: vec![0, 256, 512, 1024],
    };
    for guessed in ["audio/ogg", "application/octet-stream", "video/ogg", "?"] {
        let (source, mime, config) = attachment(recorded(guessed), Some(voice.clone())).unwrap();
        // An audio type, or the SDK sends a file or a video without the details.
        assert_eq!(mime.essence_str(), "audio/ogg", "{guessed}");
        assert!(matches!(
            source,
            AttachmentSource::Data { ref filename, ref bytes }
                if filename == "voice-message.ogg" && bytes.len() == 40
        ));
        let Some(AttachmentInfo::Voice(info)) = config.info else {
            panic!("not a voice message: {guessed}");
        };
        assert_eq!(info.duration, Some(Duration::from_millis(12_340)));
        assert_eq!(info.size, UInt::new(40));
        assert_eq!(info.waveform, Some(vec![0.0, 0.25, 0.5, 1.0]));
        assert!(config.thumbnail.is_none());
    }
}

#[test]
fn the_waveform_of_a_voice_message_is_bounded_and_never_missing() {
    let levels = |waveform: Vec<u16>| {
        let voice = VoiceMeta {
            duration: Duration::from_secs(3),
            waveform,
        };
        let prepared = Prepared {
            name: "x.ogg".to_owned(),
            bytes: ogg(4),
            mime: "audio/ogg".to_owned(),
            picture: None,
            video: None,
        };
        let (_, _, config) = attachment(prepared, Some(voice)).unwrap();
        let Some(AttachmentInfo::Voice(info)) = config.info else {
            panic!("not a voice message");
        };
        assert_eq!(info.duration, Some(Duration::from_secs(3)));
        info.waveform
            .expect("without one the SDK leaves the details out")
    };
    // Too loud is cut to the loudest.
    assert_eq!(levels(vec![1024, 1025, u16::MAX]), [1.0, 1.0, 1.0]);
    // Too many: the loudest of each stretch, so every kept value is the loud one.
    let long: Vec<u16> = (0..10_000)
        .map(|n| if n % 10 == 0 { 768 } else { 3 })
        .collect();
    let kept = levels(long);
    assert_eq!(kept.len(), crate::audio::MAX_WAVEFORM);
    assert!(kept.iter().all(|level| *level == 0.75));
    // None at all: a short flat one stands in.
    let flat = levels(Vec::new());
    assert_eq!(flat.len(), 16);
    assert!(flat.iter().all(|level| *level == 0.0));
    // What the SDK makes of the values is what was given (it multiplies by 1024).
    let odd = vec![1, 333, 1023];
    let back: Vec<u16> = levels(odd.clone())
        .into_iter()
        .map(|level| (level.clamp(0.0, 1.0) * 1024.0) as u16)
        .collect();
    assert_eq!(back, odd);
}

#[test]
fn what_is_no_believable_voice_message_is_refused_in_plain_words() {
    let recorded = |bytes: Vec<u8>| Prepared {
        name: "voice-0123456789abcdef.ogg".to_owned(),
        bytes,
        mime: "audio/ogg".to_owned(),
        picture: None,
        video: None,
    };
    let voice = |duration| {
        Some(VoiceMeta {
            duration,
            waveform: vec![1, 2, 3],
        })
    };
    let refused = |prepared, voice| match attachment(prepared, voice) {
        Ok(_) => panic!("it would have been sent"),
        Err(reason) => reason,
    };
    // Not Ogg: empty, something else, or only nearly.
    for bytes in [
        Vec::new(),
        b"RIFF....WAVE".to_vec(),
        b"Ogg".to_vec(),
        b" OggS".to_vec(),
    ] {
        let reason = refused(recorded(bytes), voice(Duration::from_secs(3)));
        assert_eq!(
            reason,
            "The voice message is not an Ogg recording and was not sent"
        );
    }
    // The same bytes go out as a plain sound: the rule is about voice messages.
    assert!(attachment(recorded(b"RIFF....WAVE".to_vec()), None).is_ok());
    // A length nobody would believe; the longest believable one is taken.
    let reason = refused(
        recorded(ogg(40)),
        voice(crate::audio::MAX_DURATION + Duration::from_millis(1)),
    );
    assert_eq!(reason, "The voice message is too long and was not sent");
    assert!(attachment(recorded(ogg(40)), voice(crate::audio::MAX_DURATION)).is_ok());
}

#[test]
fn each_file_of_a_send_is_what_it_was_given_as() {
    let root = std::env::temp_dir().join(format!("matrix-rat-voice-order-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let plain = root.join("song.ogg");
    let recording = root.join("voice-0123456789abcdef.ogg");
    std::fs::write(&plain, ogg(30)).unwrap();
    std::fs::write(&recording, ogg(50)).unwrap();
    let voice = VoiceMeta {
        duration: Duration::from_secs(4),
        waveform: vec![512; 8],
    };
    // The voice message second, after a plain file of the same type.
    let files = vec![
        OutgoingFile::from(plain.clone()),
        OutgoingFile {
            source: Source::Path(recording.clone()),
            voice: Some(voice.clone()),
        },
    ];
    let ready: Vec<_> = files
        .into_iter()
        .map(|file| ready(file, Metadata::Keep, None).unwrap())
        .collect();
    let [
        (first_told, first_source, _, first),
        (told, source, mime, second),
    ] = <[_; 2]>::try_from(ready).ok().unwrap();
    assert_eq!(first_told, "song.ogg");
    assert!(matches!(
        first_source,
        AttachmentSource::Data { ref filename, ref bytes }
            if filename == "song.ogg" && bytes.len() == 30
    ));
    assert!(matches!(
        first.info,
        Some(AttachmentInfo::Audio(BaseAudioInfo {
            duration: None,
            waveform: None,
            ..
        }))
    ));
    assert_eq!(told, "the voice message");
    assert_eq!(mime.essence_str(), "audio/ogg");
    assert!(matches!(
        source,
        AttachmentSource::Data { ref filename, ref bytes }
            if filename == "voice-message.ogg" && bytes.len() == 50
    ));
    let Some(AttachmentInfo::Voice(info)) = second.info else {
        panic!("the second file is not a voice message");
    };
    assert_eq!(info.duration, Some(Duration::from_secs(4)));
    assert_eq!(info.waveform, Some(vec![0.5; 8]));

    // A recording that cannot be read or sent is not called by its file's name.
    let failed = |path: &std::path::Path, limit| {
        let file = OutgoingFile {
            source: Source::Path(path.to_owned()),
            voice: Some(voice.clone()),
        };
        match super::ready(file, Metadata::Keep, limit) {
            Ok(_) => panic!("it would have been sent"),
            Err(reason) => reason.told(),
        }
    };
    std::fs::remove_file(&recording).unwrap();
    assert_eq!(failed(&recording, None), "The voice message does not exist");
    let large = failed(&plain, Some(10));
    assert!(
        large.starts_with("The voice message is too large"),
        "{large}"
    );
    assert!(!large.contains("song"), "{large}");
    let _ = std::fs::remove_dir_all(root);
}

/// Bytes in memory (the browser's) go out as a file read from disk does: under the
/// name they are shown with, their type, a picture with its size and small version;
/// with voice details as a voice message under the fixed name.
#[test]
fn files_from_bytes_go_out_as_files_from_disk_do() {
    let bytes = |name: &str, mime: &str, data: Vec<u8>| -> OutgoingFile {
        Source::Bytes {
            name: name.to_owned(),
            mime: mime.to_owned(),
            data: data.into(),
            video: None,
            small: None,
        }
        .into()
    };
    let png = crate::upload::tests::png(1200, 700);
    let (told, source, mime, config) = ready(
        bytes("photos/../cat.png", "image/png", png.clone()),
        Metadata::Keep,
        None,
    )
    .unwrap();
    assert_eq!(told, "cat.png");
    assert_eq!(mime, mime::IMAGE_PNG);
    assert!(matches!(
        source,
        AttachmentSource::Data { ref filename, ref bytes } if filename == "cat.png" && *bytes == png
    ));
    let Some(AttachmentInfo::Image(info)) = config.info else {
        panic!("not a picture");
    };
    assert_eq!((info.width, info.height), (UInt::new(1200), UInt::new(700)));
    assert!(config.thumbnail.is_some());

    let (told, _, mime, config) = ready(
        bytes("notes.txt", "", b"some notes".to_vec()),
        Metadata::Keep,
        None,
    )
    .unwrap();
    assert_eq!(
        (told.as_str(), mime.essence_str()),
        ("notes.txt", "text/plain")
    );
    assert!(matches!(config.info, Some(AttachmentInfo::File(_))));
    // The server's limit.
    let refused = ready(
        bytes("notes.txt", "", b"some notes".to_vec()),
        Metadata::Keep,
        Some(4),
    );
    assert!(refused.is_err_and(|why| why.told().starts_with("notes.txt is too large")));

    // With voice details: a voice message, never called by the name it came with.
    let mut voice = bytes("my-secret-recording.ogg", "audio/ogg", ogg(40));
    voice.voice = Some(VoiceMeta {
        duration: Duration::from_secs(2),
        waveform: vec![512; 4],
    });
    assert_eq!(format!("{voice:?}"), "OutgoingFile(40 bytes, voice)");
    let (told, source, _, config) = ready(voice, Metadata::Keep, None).unwrap();
    assert_eq!(told, "the voice message");
    assert!(matches!(
        source,
        AttachmentSource::Data { ref filename, .. } if filename == "voice-message.ogg"
    ));
    assert!(matches!(config.info, Some(AttachmentInfo::Voice(_))));
    // A length only, never the name or the content.
    let plain = bytes("secret-plan.pdf", "application/pdf", b"%PDF".to_vec());
    assert_eq!(format!("{plain:?}"), "OutgoingFile(4 bytes)");
}

#[test]
fn captions_keep_their_formatting() {
    let caption = caption_content(crate::format::parse("look at **this**"))
        .0
        .unwrap();
    assert_eq!(caption.body, "look at **this**");
    assert_eq!(
        caption.formatted.unwrap().body,
        "look at <strong>this</strong>"
    );
    let plain = caption_content(crate::format::parse("just words"))
        .0
        .unwrap();
    assert!(plain.formatted.is_none());
    assert!(
        caption_content(crate::format::parse("/me waves"))
            .0
            .is_none()
    );
}
