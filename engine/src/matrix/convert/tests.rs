use super::*;
use jiff::SignedDuration;
use matrix_sdk_ui::timeline::EncryptedMessage;

/// A room's creation as the timeline has it, naming `predecessor` (if any) as the
/// room it continues.
fn created(predecessor: Option<&str>) -> AnyOtherStateEventContentChange {
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::room::create::{PreviousRoom, RoomCreateEventContent};
    let mut content = RoomCreateEventContent::new_v11();
    content.predecessor =
        predecessor.map(|id| PreviousRoom::new(RoomId::parse(id).expect("a room id")));
    AnyOtherStateEventContentChange::RoomCreate(StateEventContentChange::Original {
        content,
        prev_content: None,
    })
}

#[test]
fn a_failure_that_may_pass_says_it_is_tried_again() {
    let says = |reason: &str, may_pass| send_error(reason.to_owned(), may_pass);
    assert_eq!(
        says("the server could not be reached", true),
        "the server could not be reached · trying again"
    );
    assert_eq!(says("", true), "trying again");
    assert_eq!(
        says("not allowed in this room", false),
        "not allowed in this room"
    );
}

/// Only the creation of a room leads back to an older one, whatever is said of another
/// event.
#[test]
fn nothing_but_the_creation_of_a_room_continues_an_older_one() {
    let nobody = HashSet::new();
    let ann = matrix_sdk::ruma::user_id!("@ann:example.org");
    let continues = |what: StateEventType| {
        let says = Says::State {
            what,
            continues: true,
        };
        let profile = TimelineDetails::Unavailable;
        say(Message::default(), says, ann, &profile, ann, &nobody).map(|m| m.continues)
    };
    assert_eq!(continues(StateEventType::RoomCreate), Some(true));
    assert_eq!(continues(StateEventType::RoomName), Some(false));
    assert_eq!(continues(StateEventType::RoomEncryption), Some(false));
    assert_eq!(continues(StateEventType::RoomJoinRules), None);
}

/// A room made by an upgrade leads back to the old room; one made from nothing does
/// not, nor one whose creation names something that is no usable room id. (A room
/// naming itself is caught where its id is known: `crate::replaced::Lineage::read`,
/// on which the timeline's link depends.)
#[test]
fn the_creation_of_a_room_made_by_an_upgrade_leads_back() {
    assert!(continues_older(&created(Some("!old:example.org"))));
    assert!(continues_older(&created(Some("!opaquev12roomid"))));
    assert!(!continues_older(&created(None)));
    // Accepted by the parser, refused as an id to go to.
    assert!(!continues_older(&created(Some("!old\u{202e}:example.org"))));
    assert!(!continues_older(&created(Some("!old:exa mple.org"))));
    // Self-referential: valid as an id, and dropped by the room's lineage.
    let own = "!new:example.org";
    assert!(continues_older(&created(Some(own))));
    let lineage = crate::replaced::Lineage::read(own, None, Some(own), Some("@alice:example.org"));
    assert_eq!(lineage.predecessor, None);
}

#[test]
fn bounded_html_drops_empty_and_oversized_and_falls_back_to_plain_body() {
    use matrix_sdk::ruma::html::{Html, HtmlSanitizerMode, Limits, RemoveReplyFallback};

    assert_eq!(bounded_html_with_limit(None, 32), None);
    let empty = FormattedBody::html("");
    assert_eq!(bounded_html_with_limit(Some(&empty), 32), None);

    let small = FormattedBody::html("<p><b>hi</b></p>");
    assert_eq!(
        bounded_html_with_limit(Some(&small), 32),
        Some("<p><b>hi</b></p>".to_owned())
    );

    let over = FormattedBody::html("<p>this formatted body is too long</p>");
    assert_eq!(bounded_html_with_limit(Some(&over), 16), None);

    // Exercise patched `ruma-html` limits via `matrix_sdk::ruma::html` inside
    // `cargo test --workspace`: input, attributes, nodes (incl. active formatting),
    // depth, and output.
    let base = Limits {
        max_input_bytes: 256,
        max_attributes: 8,
        max_nodes: 32,
        max_depth: 16,
        max_output_bytes: 256,
    };
    let too_long = Html::parse_with_limits(
        "<p>hello world from test</p>",
        Limits {
            max_input_bytes: 12,
            ..base
        },
    );
    assert!(too_long.limits_exceeded());
    assert_eq!(too_long.to_string(), "");

    let attr_cap = Limits {
        max_attributes: 2,
        ..base
    };
    let too_many_attrs = Html::parse_with_limits(r#"<a a="1" b="2" c="3">x</a>"#, attr_cap);
    assert!(too_many_attrs.limits_exceeded());
    assert_eq!(too_many_attrs.to_string(), "");
    let after_rawtext = Html::parse_with_limits(
        r#"<title><x a="</title><a a="1" b="2" c="3">x</a>"#,
        attr_cap,
    );
    assert!(after_rawtext.limits_exceeded());
    assert_eq!(after_rawtext.to_string(), "");
    let multiword_attr = Html::parse_with_limits(
        r#"<a title="one two three four" href="https://example.org">x</a>"#,
        attr_cap,
    );
    assert!(!multiword_attr.limits_exceeded());

    let node_cap = Limits {
        max_nodes: 10,
        ..base
    };
    let too_many_nodes =
        Html::parse_with_limits("<p><b><i>a</p><p>b</p><p>c</p><p>d</p>", node_cap);
    assert!(too_many_nodes.limits_exceeded());
    assert_eq!(too_many_nodes.to_string(), "");
    for edge in ["</p></p></p></p>", "<b><i><a>x</b>y</i>z</a>"] {
        let tight = Html::parse_with_limits(
            edge,
            Limits {
                max_nodes: 3,
                ..base
            },
        );
        assert!(tight.limits_exceeded(), "{edge}");
        assert_eq!(tight.to_string(), "", "{edge}");
    }

    let depth_cap = Limits {
        max_depth: 4,
        ..base
    };
    let too_deep =
        Html::parse_with_limits("<b><b><b><b><b><b>hi</b></b></b></b></b></b>", depth_cap);
    assert!(too_deep.limits_exceeded());
    assert_eq!(too_deep.to_string(), "");
    let ok_depth = Html::parse_with_limits("<b><b><b><b>hi</b></b></b></b>", depth_cap);
    assert!(!ok_depth.limits_exceeded());
    assert_eq!(ok_depth.to_string(), "<b><b><b><b>hi</b></b></b></b>");

    // End-to-end: sanitizer output limit returns empty string -> bounded_html returns
    // None -> Rich::of displays plain fallback instead of a blank message.
    let output_cap = Limits {
        max_output_bytes: 24,
        ..base
    };
    let sanitized = matrix_sdk::ruma::html::sanitize_html_with_limits(
        r#"<p><a href="https://example.org/long">x</a></p><p>y</p>"#,
        HtmlSanitizerMode::Compat,
        RemoveReplyFallback::Yes,
        output_cap,
    );
    assert_eq!(sanitized, "");
    let fb = FormattedBody::html(sanitized);
    let kept = bounded_html(Some(&fb));
    assert_eq!(kept, None);
    let rich = crate::rich::Rich::of(kept.as_deref(), "plain fallback");
    let text: String = rich.all_segments().map(|s| s.text.as_str()).collect();
    assert_eq!(text, "plain fallback");
}

#[test]
fn every_cause_the_sdk_knows_gets_its_own_words() {
    #[allow(deprecated)]
    let megolm = |cause| EncryptedMessage::MegolmV1AesSha2 {
        sender_key: None,
        device_id: None,
        session_id: "session".to_owned(),
        cause,
    };
    let causes = [
        (UtdCause::Unknown, UtdWhy::NoKey),
        (UtdCause::SentBeforeWeJoined, UtdWhy::SentBeforeJoin),
        (
            UtdCause::VerificationViolation,
            UtdWhy::SenderIdentityChanged,
        ),
        (UtdCause::UnsignedDevice, UtdWhy::SenderDeviceUnsigned),
        (UtdCause::UnknownDevice, UtdWhy::SenderDeviceUnknown),
        (
            UtdCause::HistoricalMessageAndBackupIsDisabled,
            UtdWhy::HistoryNoBackup,
        ),
        (
            UtdCause::HistoricalMessageAndDeviceIsUnverified,
            UtdWhy::HistoryNeedsVerification,
        ),
        (
            UtdCause::WithheldForUnverifiedOrInsecureDevice,
            UtdWhy::WithheldUnverified,
        ),
        (UtdCause::WithheldBySender, UtdWhy::Withheld),
        (UtdCause::Malformed, UtdWhy::Malformed),
    ];
    let mut texts = HashSet::new();
    for (cause, why) in causes {
        assert_eq!(utd_why(megolm(cause).utd_cause()), why);
        // One line each, different from all others, and none names an id.
        let text = why.text();
        assert!(texts.insert(text), "{text}");
        assert!(!text.contains('\n') && !text.contains("session"), "{text}");
        assert!(!why.advice().is_empty());
    }
    assert_eq!(
        utd_why(EncryptedMessage::Unknown.utd_cause()),
        UtdWhy::Unsupported
    );
    assert_eq!(
        utd_why(
            EncryptedMessage::OlmV1Curve25519AesSha2 {
                sender_key: "key".to_owned()
            }
            .utd_cause()
        ),
        UtdWhy::Unsupported
    );
    assert!(texts.insert(UtdWhy::Unsupported.text()));
}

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
fn day_labels() {
    let now = Zone::Local
        .earliest(jiff::civil::date(2026, 11, 12).at(15, 0, 0, 0))
        .unwrap();
    let before = |hours| Zone::Local.at(now - SignedDuration::from_hours(hours));
    let now = Zone::Local.at(now);
    assert_eq!(day_label(&now, &now), "Today");
    assert_eq!(day_label(&before(20), &now), "Yesterday");
    assert_eq!(day_label(&before(9 * 24), &now), "Tue 3 Nov 2026");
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
fn a_poll_made_to_be_huge_is_cut_down() {
    let own = matrix_sdk::ruma::user_id!("@me:example.org").to_owned();
    let mut answers: Vec<(String, String)> = (0..500)
        .map(|n| (format!("a{n}"), format!("Answer {n}")))
        .collect();
    answers.insert(0, (String::new(), "no id".into()));
    answers.insert(1, ("x".repeat(300), "a huge id".into()));
    answers.insert(2, ("long".into(), "y".repeat(5000)));
    let mut message = Message::default();
    let poll = Poll {
        question: "q".repeat(5000),
        disclosed: true,
        max_selections: 1,
        answers,
        votes: HashMap::new(),
        ended: false,
        edited: false,
        editable: false,
    };
    convert_poll(&mut message, poll, &own, &HashSet::new());
    let poll = message.poll.as_ref().unwrap();
    assert_eq!(poll.answers.len(), crate::modal::MAX_POLL_ANSWERS);
    assert_eq!(poll.answers[0].id, "long");
    assert_eq!(poll.answers[0].text.chars().count(), 600);
    assert_eq!(poll.question.chars().count(), 600);
}

#[test]
fn poll_conversion_respects_disclosed_ignored_voters_and_editions() {
    use matrix_sdk::ruma::owned_user_id;
    use std::collections::HashMap;

    let own = owned_user_id!("@alice:example.org");
    let bob = owned_user_id!("@bob:example.org");
    let eve = owned_user_id!("@eve:example.org");
    let ignored = HashSet::from([eve.clone()]);

    let mut votes = HashMap::new();
    votes.insert("a1".to_owned(), vec![own.clone(), eve.clone()]);
    votes.insert("a2".to_owned(), vec![bob.clone(), eve.clone()]);

    let mut msg = Message {
        own: true,
        ..Message::default()
    };
    let poll = Poll {
        question: "Best\u{1b}[31m snack?\nPick one".into(),
        disclosed: false,
        max_selections: 2,
        answers: vec![
            ("a1".into(), "Chips\x07".into()),
            ("a2".into(), "Fruit".into()),
        ],
        votes: votes.clone(),
        ended: false,
        edited: true,
        editable: false,
    };
    convert_poll(&mut msg, poll, &own, &ignored);
    let p = msg.poll.as_ref().expect("poll populated");
    assert!(msg.edited);
    assert_eq!(p.question, "Best[31m snack? Pick one");
    assert!(!p.disclosed);
    assert!(!p.shows_counts());
    assert!(p.is_multi());
    assert!(!msg.editable());
    assert_eq!(p.answers[0].text, "Chips");
    assert_eq!(p.answers[0].votes, 1);
    assert!(p.answers[0].own);
    assert_eq!(p.answers[1].votes, 1);
    assert!(!p.answers[1].own);
    assert_eq!(p.total_voters, 2);
    // Plain fallback must never reveal vote counts for an open undisclosed poll.
    assert!(!msg.body.contains("1 vote"));
    assert!(msg.body.contains("Best[31m snack? Pick one"));

    let mut ended_msg = Message {
        own: true,
        ..Message::default()
    };
    let poll = Poll {
        question: "Winner?".into(),
        disclosed: false,
        max_selections: 1,
        answers: vec![("a1".into(), "One".into()), ("a2".into(), "Two".into())],
        votes,
        ended: true,
        edited: false,
        editable: true,
    };
    convert_poll(&mut ended_msg, poll, &own, &ignored);
    let ended_p = ended_msg.poll.as_ref().unwrap();
    assert!(ended_p.ended);
    assert!(ended_p.shows_counts());
    assert!(!ended_msg.editable());
    assert_eq!(ended_p.winner_max(), 1);
}

fn test_event(uid: &str, event: &str, body: &str) -> Message {
    Message {
        id: uid.to_owned(),
        item: Some(ItemRef::Event(event.to_owned())),
        body: body.to_owned(),
        day: "Today".to_owned(),
        ..Message::default()
    }
}

fn test_marker(uid: &str) -> Message {
    Message {
        id: uid.to_owned(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    }
}

fn summary(messages: &[Message]) -> Vec<(&str, Option<&str>, &str)> {
    messages
        .iter()
        .map(|m| {
            let key = match m.item.as_ref() {
                Some(ItemRef::Event(id)) => Some(id.as_str()),
                Some(ItemRef::Transaction(id)) => Some(id.as_str()),
                None => None,
            };
            (m.id.as_str(), key, m.body.as_str())
        })
        .collect()
}

#[test]
fn dedup_collapses_repeated_block_with_latest_content() {
    use crate::model::{ReadBy, Reader};

    let stale_reader = ReadBy {
        readers: vec![Reader {
            name: "Bob".to_owned(),
            time: "12:00".to_owned(),
            ..Default::default()
        }],
        total: 1,
    };
    let fresh_reader = ReadBy {
        readers: vec![Reader {
            name: "Carol".to_owned(),
            time: "12:05".to_owned(),
            ..Default::default()
        }],
        total: 1,
    };

    let mut e471_first = test_event("u1", "$471", "original 471");
    e471_first.read_by = stale_reader;
    let mut e471_later = test_event("u6", "$471", "edited 471");
    e471_later.edited = true;
    e471_later.reactions = vec![Reaction {
        key: "👍".to_owned(),
        count: 1,
        own: true,
        failed: false,
    }];
    // SDK moved the receipt off the trailing copy; copy 1 held a stale receipt.
    e471_later.read_by = ReadBy::default();

    let e472_first = test_event("u2", "$472", "v1 472");
    let e472_middle = test_event("u7", "$472", "v2 472");
    let mut e472_last = test_event("u11", "$472", "v3 472");
    e472_last.read_by = fresh_reader.clone();

    let e473_first = test_event("u3", "$473", "473");
    let mut e473_later = test_event("u8", "$473", "Message deleted");
    e473_later.kind = MsgKind::Redacted;

    let mut messages = vec![
        test_event("u0", "$470", "470"),
        e471_first,
        e472_first,
        e473_first,
        test_event("u4", "$474", "474 v1"),
        e471_later,
        e472_middle,
        e473_later,
        test_event("u9", "$474", "474 v2"),
        test_event("u10", "$475", "475"),
        e472_last,
    ];

    let mut dedup = EventDedup::default();
    dedup.dedup(&mut messages);

    assert_eq!(
        summary(&messages),
        vec![
            ("u0", Some("$470"), "470"),
            ("u1", Some("$471"), "edited 471"),
            ("u2", Some("$472"), "v3 472"),
            ("u3", Some("$473"), "Message deleted"),
            ("u4", Some("$474"), "474 v2"),
            ("u10", Some("$475"), "475"),
        ]
    );
    assert!(messages[1].edited);
    assert_eq!(messages[1].reactions.len(), 1);
    assert!(messages[1].read_by.is_empty());
    assert_eq!(messages[2].read_by, fresh_reader);
    assert_eq!(messages[3].kind, MsgKind::Redacted);
}

/// Of an event held twice, the SDK decrypts the copy it finds by position when keys
/// come in from a key file, which can be the first: the second, still locked, does
/// not hide it. Decrypted last, the last copy wins as before.
#[test]
fn dedup_keeps_the_decrypted_copy_of_an_event() {
    let locked = |id: &str, event: &str| {
        let mut message = test_event(id, event, "Unable to decrypt");
        message.kind = MsgKind::Undecryptable;
        message
    };
    let mut messages = vec![
        test_event("u1", "$1", "readable now"),
        locked("u2", "$2"),
        locked("u3", "$1"),
        test_event("u4", "$2", "readable too"),
    ];
    EventDedup::default().dedup(&mut messages);
    assert_eq!(
        summary(&messages),
        vec![
            ("u1", Some("$1"), "readable now"),
            ("u2", Some("$2"), "readable too"),
        ]
    );
    assert!(
        messages
            .iter()
            .all(|message| message.kind != MsgKind::Undecryptable)
    );
}

/// The log hears once of a room's timeline that held events twice, however often it is
/// drawn, and nothing of the messages.
#[test]
fn the_log_says_once_that_a_room_held_events_twice() {
    let mut clean = vec![
        test_event("u0", "$private-a", "secret words"),
        test_event("u1", "$private-b", "more"),
    ];
    clean[0].sender = "Secret Name".to_owned();
    let mut twice = clean.clone();
    twice.extend(clean.clone());
    let drawn = |messages: &[Message]| {
        crate::logging::logged("matrix_rat=debug", || {
            let mut dedup = EventDedup::default();
            for _ in 0..3 {
                dedup.dedup(&mut messages.to_vec());
            }
        })
    };
    assert_eq!(drawn(&clean), "");
    let log = drawn(&twice);
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("net=\"room\" copies=2"), "{log}");
    for private in ["private", "secret", "Secret", "$"] {
        assert!(!log.contains(private), "{private} in the log: {log}");
    }
}

#[test]
fn dedup_keeps_non_event_items_and_clean_list_untouched() {
    let local = |uid: &str, txn: &str, body: &str| Message {
        id: uid.to_owned(),
        item: Some(ItemRef::Transaction(txn.to_owned())),
        body: body.to_owned(),
        ..Message::default()
    };
    let virtual_msg = |uid: &str, body: &str| Message {
        id: uid.to_owned(),
        item: None,
        body: body.to_owned(),
        ..Message::default()
    };

    let original = vec![
        test_event("u0", "$1", "one"),
        test_marker("rm"),
        test_event("u1", "$2", "two"),
        virtual_msg("v0", "virtual"),
        local("l0", "txn-a", "sending a"),
        local("l1", "txn-b", "sending b"),
    ];
    let mut messages = original.clone();
    let mut dedup = EventDedup::default();
    dedup.dedup(&mut messages);
    assert_eq!(summary(&messages), summary(&original));

    // Reusing the scratch buffer on another repeat-free update does not reallocate it.
    let cap_before = dedup.seen.capacity();
    assert!(cap_before >= original.len());
    dedup.dedup(&mut messages);
    assert_eq!(dedup.seen.capacity(), cap_before);
    assert_eq!(summary(&messages), summary(&original));

    // Even if the slow path runs (as after a hash collision), a unique list stays intact.
    dedup_with_latest(&mut messages);
    assert_eq!(summary(&messages), summary(&original));

    // Non-event items stay untouched when another event in the list repeats.
    let mut mixed = vec![
        test_event("u0", "$1", "one old"),
        virtual_msg("v0", "virtual 1"),
        test_event("u1", "$1", "one new"),
        virtual_msg("v1", "virtual 2"),
        local("l0", "txn-a", "echo 1"),
        local("l1", "txn-a", "echo 2"),
    ];
    dedup.dedup(&mut mixed);
    assert_eq!(
        summary(&mixed),
        vec![
            ("u0", Some("$1"), "one new"),
            ("v0", None, "virtual 1"),
            ("v1", None, "virtual 2"),
            ("l0", Some("txn-a"), "echo 1"),
            ("l1", Some("txn-a"), "echo 2"),
        ]
    );
}

#[test]
fn dedup_keeps_read_marker_after_its_anchor_event() {
    let mut dedup = EventDedup::default();
    let run = |dedup: &mut EventDedup, mut list: Vec<Message>| -> Vec<String> {
        dedup.dedup(&mut list);
        list.into_iter()
            .map(|m| match m.kind {
                MsgKind::ReadMarker => "RM".to_owned(),
                _ => m.body,
            })
            .collect()
    };

    // ReadMarker before the repeated block stays before it.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_marker("rm"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "RM", "471'", "472'", "473"]
    );

    // ReadMarker placed by the SDK between copy 1 and copy 2 (fully_read = $472 before
    // replay): stays right after $472', before $473 (or trailing when nothing follows).
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_marker("rm"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_marker("rm"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
            ],
        ),
        ["470", "471'", "472'", "RM"]
    );

    // ReadMarker placed inside copy 2 (set_fully_read_event($472) after replay):
    // relocates right after surviving $472', whether or not $475 follows.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$473", "473"),
                test_event("u4", "$474", "474"),
                test_event("u5", "$471", "471'"),
                test_event("u6", "$472", "472'"),
                test_marker("rm"),
                test_event("u7", "$473", "473'"),
                test_event("u8", "$474", "474'"),
                test_event("u9", "$475", "475"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473'", "474'", "475"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$473", "473"),
                test_event("u4", "$474", "474"),
                test_event("u5", "$471", "471'"),
                test_event("u6", "$472", "472'"),
                test_marker("rm"),
                test_event("u7", "$473", "473'"),
                test_event("u8", "$474", "474'"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473'", "474'"]
    );

    // ReadMarker immediately after copy 2, after the block, or at index 0.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_marker("rm"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$471", "471'"),
                test_event("u3", "$472", "472"),
                test_marker("rm"),
                test_event("u4", "$473", "473"),
            ],
        ),
        ["470", "471'", "472", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_marker("rm"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
            ],
        ),
        ["RM", "471'", "472'"]
    );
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

#[test]
fn second_invitation_of_already_invited_user_says_invited_again() {
    assert_eq!(
        membership_change_text(Some(MembershipChange::None), true, "Alice"),
        "was invited again by Alice"
    );
    assert_eq!(
        membership_change_text(Some(MembershipChange::None), false, "Alice"),
        "changed membership"
    );
    assert_eq!(
        membership_change_text(Some(MembershipChange::Invited), true, "Alice"),
        "was invited by Alice"
    );
    assert_eq!(
        membership_change_text(None, true, "Alice"),
        "changed membership"
    );
}
