use matrix_sdk::ruma::UInt;
use matrix_sdk::ruma::events::room::{ImageInfo as RumaImageInfo, MediaSource};
use matrix_sdk::ruma::serde::Raw;

use super::{
    attach_media, audio_meta, format_duration, format_location, image_fallback, image_info,
    is_mau_gif, sticker_parts, waveform_bars,
};
use crate::model::{AudioMeta, ImageSource, MediaKind, Message};

#[test]
fn image_info_is_taken_from_the_event_and_made_safe() {
    use matrix_sdk::ruma::events::room::ThumbnailInfo;
    use matrix_sdk::ruma::{UInt, mxc_uri};

    let mut info = RumaImageInfo::new();
    info.width = UInt::new(640);
    info.height = UInt::new(480);
    info.size = UInt::new(12_345);
    info.blurhash = Some("LlMF%n00%#MwS|WCWEM{R*bbWBbH".to_owned());
    info.is_animated = Some(true);
    let mut thumbnail = ThumbnailInfo::new();
    thumbnail.size = UInt::new(900);
    info.thumbnail_info = Some(Box::new(thumbnail));
    info.thumbnail_source = Some(MediaSource::Plain(
        mxc_uri!("mxc://example.org/thumb").to_owned(),
    ));
    let source = MediaSource::Plain(mxc_uri!("mxc://example.org/abc").to_owned());
    let image = image_info(
        source.clone(),
        "cat\u{1b}[31m.png",
        Some("look\u{7} at it"),
        Some(&info),
    );
    assert_eq!(image.key, "mxc://example.org/abc");
    assert_eq!(image.name, "cat[31m.png");
    assert_eq!(image.caption.as_deref(), Some("look at it"));
    assert_eq!(image.dimensions, Some((640, 480)));
    assert_eq!(image.size, Some(12_345));
    assert_eq!(image.animated, Some(true));
    let ImageSource::Matrix(media) = &image.source else {
        panic!("not a Matrix source");
    };
    assert!(matches!(
        media.thumbnail,
        Some((MediaSource::Plain(_), Some(900)))
    ));
    assert_eq!(image_fallback(&image), "🖼  cat[31m.png\nlook at it");
    // The key of an encrypted file must not show up in debug output.
    assert_eq!(format!("{:?}", image.source), "Matrix");
    // Nor its blurred preview, which is content.
    assert_eq!(
        image.blurhash.as_ref().map(|hash| hash.as_str()),
        Some("LlMF%n00%#MwS|WCWEM{R*bbWBbH")
    );
    assert!(!format!("{image:?}").contains("LlMF"));

    // No info at all: no dimensions, and an empty name gets a stand-in.
    let bare = image_info(source, " ", None, None);
    assert_eq!(bare.name, "image");
    assert_eq!(bare.dimensions, None);
    assert!(bare.caption.is_none());
    assert!(bare.blurhash.is_none());
    assert!(bare.animated.is_none());
    assert_eq!(image_fallback(&bare), "🖼  image");
    // So does one that shows nothing, of a picture and of any other file.
    let source = MediaSource::Plain(mxc_uri!("mxc://example.org/abc").to_owned());
    let unseen = "\u{200b}\u{2800}";
    assert_eq!(image_info(source.clone(), unseen, None, None).name, "image");
    let mut message = Message::default();
    attach_media(
        &mut message,
        MediaKind::File,
        "",
        &source,
        unseen,
        None,
        None,
        None,
        None,
    );
    assert_eq!(message.file.unwrap().name, "attachment");

    // Nonsense dimensions are ignored instead of trusted.
    let mut zero = RumaImageInfo::new();
    zero.width = UInt::new(0);
    zero.height = UInt::new(10);
    let source = MediaSource::Plain(mxc_uri!("mxc://example.org/abc").to_owned());
    assert_eq!(image_info(source, "a", None, Some(&zero)).dimensions, None);
}

/// What is no BlurHash is not kept, however long it is; its picture is.
#[test]
fn a_blurred_preview_that_is_none_is_left_out() {
    use matrix_sdk::ruma::mxc_uri;

    for text in [
        String::new(),
        "LlMF%n00%#MwS|WCWEM{R*bbWBb".to_owned(),
        "\u{1b}[31m00MF%n".to_owned(),
        "0".repeat(1 << 20),
    ] {
        let mut info = RumaImageInfo::new();
        info.blurhash = Some(text);
        let source = MediaSource::Plain(mxc_uri!("mxc://example.org/abc").to_owned());
        let image = image_info(source, "cat.png", None, Some(&info));
        assert!(image.blurhash.is_none());
        assert_eq!(image.name, "cat.png");
    }
}

#[test]
fn a_sticker_is_a_small_picture_named_by_its_body_made_safe() {
    use matrix_sdk::ruma::events::sticker::StickerEventContent;
    use matrix_sdk::ruma::{UInt, mxc_uri};

    let sticker = |body: &str, info: RumaImageInfo| {
        let url = mxc_uri!("mxc://example.org/crab").to_owned();
        sticker_parts(&StickerEventContent::new(body.to_owned(), info, url))
    };
    let mut info = RumaImageInfo::new();
    info.width = UInt::new(256);
    info.height = UInt::new(192);
    info.size = UInt::new(4096);
    info.mimetype = Some("image/gif".to_owned());
    let (image, body) = sticker("Waving crab", info);
    assert!(image.sticker);
    assert_eq!(image.name, "Waving crab");
    assert_eq!(body, "[sticker] Waving crab");
    // A sticker has no caption: with its picture drawn, no text goes with it.
    assert!(image.caption.is_none());
    assert_eq!(image.key, "mxc://example.org/crab");
    assert_eq!(image.dimensions, Some((256, 192)));
    assert_eq!(image.size, Some(4096));
    let ImageSource::Matrix(media) = &image.source else {
        panic!("not a Matrix source");
    };
    assert!(
        matches!(&media.full, MediaSource::Plain(url) if url.as_str() == "mxc://example.org/crab")
    );
    assert!(media.thumbnail.is_none());

    // The body is the sender's: what could move the cursor, colour the screen,
    // turn the line around or break it is taken out, in the picture's name and in
    // the line that stands for the picture.
    let (image, body) = sticker(
        "crab\u{1b}[31m\u{7}\r\n[alice] hi\u{202e}\u{2066}",
        RumaImageInfo::new(),
    );
    for text in [&image.name, &body] {
        assert!(
            !text
                .chars()
                .any(|c| c == '\n' || crate::text::unsafe_char(c)),
            "{text:?}"
        );
    }
    assert!(body.starts_with("[sticker] crab[31m"), "{body:?}");
    assert_eq!(image.dimensions, None);

    // A body that shows nothing gets a stand-in.
    let (image, body) = sticker(" \n ", RumaImageInfo::new());
    assert_eq!(image.name, "image");
    assert_eq!(body, "[sticker] image");

    // A size that makes no sense is not passed on.
    let mut zero = RumaImageInfo::new();
    zero.width = UInt::new(0);
    zero.height = UInt::new(64);
    assert_eq!(sticker("a", zero).0.dimensions, None);
}

#[test]
fn voice_audio_video_and_location_formatting() {
    use matrix_sdk::ruma::events::location::LocationContent;
    use matrix_sdk::ruma::events::room::ThumbnailInfo;
    use matrix_sdk::ruma::events::room::message::{
        AudioInfo, AudioMessageEventContent, LocationMessageEventContent, UnstableAmplitude,
        UnstableAudioDetailsContentBlock, UnstableVoiceContentBlock, VideoInfo,
        VideoMessageEventContent,
    };
    use matrix_sdk::ruma::mxc_uri;

    assert_eq!(format_duration(std::time::Duration::from_secs(0)), "0:00");
    assert_eq!(
        format_duration(std::time::Duration::from_millis(65_600)),
        "1:06"
    );
    assert_eq!(
        format_duration(std::time::Duration::from_secs(3661)),
        "1:01:01"
    );

    assert!(waveform_bars(&[]).is_none());
    let short: Vec<UnstableAmplitude> = [0u16, 512, 1024]
        .into_iter()
        .map(UnstableAmplitude::new)
        .collect();
    assert_eq!(waveform_bars(&[0, 512, 1024]).as_deref(), Some("▁▄█"));
    let long: Vec<u16> = (0u16..48).map(|n| (n * 21) % 1024).collect();
    assert_eq!(waveform_bars(&long).unwrap().chars().count(), 24);

    let mut voice_msg = Message::default();
    let mut voice_info = AudioInfo::new();
    voice_info.size = UInt::new(2_000);
    voice_info.duration = Some(std::time::Duration::from_secs(12));
    let mut voice_content = AudioMessageEventContent::plain(
        "voice.ogg".to_owned(),
        mxc_uri!("mxc://example.org/v").to_owned(),
    );
    voice_content.info = Some(Box::new(voice_info));
    voice_content.audio = Some(UnstableAudioDetailsContentBlock::new(
        std::time::Duration::from_secs(12),
        short.clone(),
    ));
    voice_content.voice = Some(UnstableVoiceContentBlock::new());
    let body = attach_media(
        &mut voice_msg,
        MediaKind::Voice,
        "🎤",
        &voice_content.source,
        voice_content.filename(),
        voice_content.caption(),
        voice_content.info.as_ref().and_then(|i| i.size),
        voice_content
            .info
            .as_ref()
            .and_then(|i| i.duration)
            .or_else(|| voice_content.audio.as_ref().map(|a| a.duration)),
        waveform_bars(&audio_meta(&voice_content).waveform).as_deref(),
    );
    assert_eq!(body, "🎤 voice.ogg · 0:12 · 2.0 kB\n▁▄█");
    // What is kept for drawing how far it has played.
    let mut info = AudioInfo::new();
    info.mimetype = Some("audio/ogg\u{1b}[31m".to_owned());
    voice_content.info = Some(Box::new(info));
    assert_eq!(
        audio_meta(&voice_content),
        AudioMeta {
            duration: Some(std::time::Duration::from_secs(12)),
            waveform: vec![0, 512, 1024],
            mime: Some("audio/ogg[31m".to_owned()),
        }
    );
    // A sender's word is bounded: no endless length, no endless waveform.
    voice_content.audio = Some(UnstableAudioDetailsContentBlock::new(
        std::time::Duration::from_secs(10_000_000),
        (0..5000u16)
            .map(|n| UnstableAmplitude::new(n % 2000))
            .collect(),
    ));
    let bounded = audio_meta(&voice_content);
    assert_eq!(bounded.duration, None);
    assert_eq!(bounded.waveform.len(), crate::audio::MAX_WAVEFORM);
    assert!(bounded.waveform.iter().all(|value| *value <= 1024));
    assert!(voice_msg.is_playable());
    assert_eq!(voice_msg.file.as_ref().unwrap().kind, MediaKind::Voice);

    let mut audio_msg = Message::default();
    let audio_content = AudioMessageEventContent::plain(
        "song.flac".to_owned(),
        mxc_uri!("mxc://example.org/a").to_owned(),
    );
    let audio_body = attach_media(
        &mut audio_msg,
        MediaKind::Audio,
        "🔊",
        &audio_content.source,
        audio_content.filename(),
        audio_content.caption(),
        None,
        None,
        None,
    );
    assert_eq!(audio_body, "🔊 song.flac");
    assert_eq!(audio_msg.file.as_ref().unwrap().kind, MediaKind::Audio);

    let mut video_info = VideoInfo::new();
    video_info.duration = Some(std::time::Duration::from_secs(90));
    video_info.size = UInt::new(4_000_000);
    let mut tinfo = ThumbnailInfo::new();
    tinfo.width = UInt::new(320);
    tinfo.height = UInt::new(180);
    video_info.thumbnail_info = Some(Box::new(tinfo));
    video_info.thumbnail_source = Some(MediaSource::Plain(
        mxc_uri!("mxc://example.org/vthumb").to_owned(),
    ));
    let mut video = VideoMessageEventContent::plain(
        "clip.mp4".to_owned(),
        mxc_uri!("mxc://example.org/vid").to_owned(),
    );
    video.info = Some(Box::new(video_info));
    assert_eq!(
        format_duration(video.info.as_ref().unwrap().duration.unwrap()),
        "1:30"
    );
    // Location formatting respects description + validates geo URIs.
    let mut loc =
        LocationMessageEventContent::new("London".to_owned(), "geo:51.5074,-0.1278".to_owned());
    loc.location = Some(LocationContent::new("geo:51.5074,-0.1278".to_owned()));
    if let Some(ref mut inner) = loc.location {
        inner.description = Some("Big\u{1b}[31m Ben".to_owned());
    }
    assert_eq!(
        format_location(&loc),
        "📍 Big[31m Ben · geo:51.5074,-0.1278"
    );

    let bad_loc =
        LocationMessageEventContent::new("Trap".to_owned(), "javascript:alert(1)".to_owned());
    assert_eq!(format_location(&bad_loc), "📍 Trap");
}

#[test]
fn mau_gif_flag_detects_bridged_looping_videos_strictly() {
    let is_mau_gif_json = |json: &str| {
        is_mau_gif(&Raw::from_json(
            serde_json::value::RawValue::from_string(json.to_owned()).unwrap(),
        ))
    };
    assert!(is_mau_gif_json(
        r#"{"content":{"msgtype":"m.video","info":{"fi.mau.gif":true}}}"#
    ));
    assert!(is_mau_gif_json(
        r#"{"content":{"msgtype":"m.video","fi.mau.gif":true}}"#
    ));
    assert!(!is_mau_gif_json(
        r#"{"content":{"msgtype":"m.video","info":{"fi.mau.gif":false}}}"#
    ));
    assert!(!is_mau_gif_json(
        r#"{"content":{"msgtype":"m.video","info":{"fi.mau.gif":"true"}}}"#
    ));
    assert!(!is_mau_gif_json(r#"{"content":{"msgtype":"m.video"}}"#));
    assert!(!is_mau_gif_json(r#""not an event""#));
}
