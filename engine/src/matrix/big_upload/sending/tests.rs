use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::executor::block_on;
use matrix_sdk::ruma::events::room::message::{
    MessageType, RoomMessageEventContent, TextMessageEventContent,
};
use matrix_sdk::ruma::events::room::{MediaSource, ThumbnailInfo};
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk::{Client, Room};

use super::super::slices::{SLICE, UploadError, gather};
use super::{ENCRYPTED_TYPE, SESSION_REFUSED, Started, message_type, upload_renewing};
use crate::matrix::MatrixEvent;
use crate::matrix::big_upload::tests::{FakeIo, big_mov, noise, picked};
use crate::matrix::big_upload::{BigUploadState, BigUploadUpdate, BigUploads};
use crate::matrix::direct::Door;
use crate::matrix::lanes::Lanes;
use crate::matrix::outbox::Outbox;
use crate::picture_metadata::Metadata;
use crate::upload::{self, BigFile};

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
        let timeline = Arc::new(
            Door::default()
                .open_timeline(&room, || room.timeline_builder())
                .await
                .unwrap(),
        );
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
