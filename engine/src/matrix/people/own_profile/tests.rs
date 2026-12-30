use std::time::Duration;

use serde_json::json;

use super::{UPLOAD_TIMEOUT, prepare_avatar_upload, remove_avatar, set_avatar, set_display_name};
use crate::files::Source;
use crate::matrix::spaces::fake::{self, Reply};
use crate::picture_metadata::{self, Metadata};

/// The own profile's name and picture are changed by requests that nothing else bounds in
/// the browser.
#[tokio::test]
async fn a_change_of_the_own_profile_without_an_answer_is_told_as_not_known() {
    use std::pin::Pin;

    use crate::matrix::requests::{STEP, TOO_SLOW};

    type Changing<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let picture = || Source::Bytes {
        name: "me.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png.as_slice().into(),
        video: None,
        small: None,
    };
    // Which request gets no answer, how long it may take, and what is told then.
    for (command, silent, most, done) in [
        ("name", "/profile/", STEP, "your display name was changed"),
        (
            "no name",
            "/profile/",
            STEP,
            "your display name was changed",
        ),
        (
            "picture",
            "/media/v3/upload",
            UPLOAD_TIMEOUT,
            "your avatar was changed",
        ),
        (
            "picture",
            "/profile/",
            UPLOAD_TIMEOUT,
            "your avatar was changed",
        ),
        ("no picture", "/profile/", STEP, "your avatar was removed"),
    ] {
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.contains(silent) {
                    Some(Reply::Never)
                } else if fake::asks_for_the_limit(request) {
                    Some(Reply::Json(fake::UPLOADS.into()))
                } else {
                    let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                    let uploads = request.path.contains("/media/v3/upload");
                    uploads.then(|| Reply::Json(uri.into()))
                }
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let mut changing: Changing = match command {
            "name" => Box::pin(set_display_name(&client, Some("Al".into()))),
            "no name" => Box::pin(set_display_name(&client, None)),
            "picture" => Box::pin(set_avatar(&client, picture(), Metadata::Keep)),
            _ => Box::pin(remove_avatar(&client)),
        };
        let began = tokio::time::Instant::now();
        let asked = async {
            while !server.requests().iter().any(|r| r.path.contains(silent)) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            said = &mut changing => panic!("{command}: {said:?} before it asked"),
            asked = tokio::time::timeout(Duration::from_secs(20), asked) => {
                asked.expect("it asks");
            }
        }
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let said = tokio::time::timeout(most * 10, changing)
            .await
            .unwrap_or_else(|_| panic!("{command}: waited for ever"));
        let told = format!("It is not known whether {done}: {TOO_SLOW}");
        assert_eq!(said, Err(told), "{command}, {silent}");
        let took = began.elapsed();
        assert!(took < most + Duration::from_secs(21), "{command}: {took:?}");
        tokio::time::resume();
    }
}

/// The picture is uploaded, and then made the account's: which of the two was refused is
/// not said.
#[tokio::test]
async fn a_picture_that_was_uploaded_and_refused_as_the_avatar_is_not_called_an_upload() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            let refused = r#"{"errcode":"M_FORBIDDEN","error":"no"}"#;
            if fake::asks_for_the_limit(request) {
                Some(fake::Reply::Json(fake::UPLOADS.into()))
            } else if request.path.contains("/media/v3/upload") {
                let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                Some(fake::Reply::Json(uri.into()))
            } else {
                let changes = request.path.contains("/profile/");
                changes.then(|| fake::Reply::Status(403, refused.into()))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = Source::Bytes {
        name: "me.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png.into_inner().as_slice().into(),
        video: None,
        small: None,
    };
    let refused = set_avatar(&client, picture, Metadata::Keep).await;
    let why = refused.unwrap_err();
    assert!(why.starts_with("Could not update your avatar: "), "{why}");
}

/// Your picture and a room's are made ready by the same code: with the setting on they
/// go without their metadata, from memory as from the disk, and one that cannot be
/// cleaned does not go; with it off they go as they are.
#[tokio::test(flavor = "multi_thread")]
async fn an_avatar_goes_without_its_metadata_or_not_at_all() {
    use image::ImageFormat;

    use crate::matrix::spaces::fake;
    use crate::picture_metadata::tests::{full, tells};

    let server = fake::Server::start(serde_json::json!({ "join": {} })).await;
    let client = fake::client(&server).await;
    let scratch = crate::upload::tests::Scratch::new("avatar-metadata");
    let in_memory = |name: &str, bytes: &[u8]| Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: bytes.into(),
        video: None,
        small: None,
    };
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Gif,
        ImageFormat::Bmp,
    ] {
        let face = full(format, 6);
        let path = scratch.file("face", &face);
        for source in [in_memory("face", &face), Source::Path(path)] {
            let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
            let (mime, bytes) = ready(Metadata::Keep).await.unwrap();
            assert_eq!(mime.essence_str(), format.to_mime_type());
            assert!(bytes == face, "{format:?}");
            let (mime, bytes) = ready(Metadata::Remove).await.unwrap();
            assert_eq!(mime.essence_str(), format.to_mime_type());
            assert!(!tells(&bytes), "{format:?}");
            let clean = picture_metadata::clean("face", None, face.clone()).unwrap();
            assert!(bytes == clean, "{format:?}");
        }
    }
    // Read as a picture by its header, and damaged behind it.
    let mut damaged = full(ImageFormat::Png, 6);
    damaged.truncate(damaged.len() / 2);
    let path = scratch.file("damaged.png", &damaged);
    for source in [in_memory("damaged.png", &damaged), Source::Path(path)] {
        let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
        assert!(ready(Metadata::Keep).await.unwrap().1 == damaged);
        assert_eq!(
            ready(Metadata::Remove).await.unwrap_err(),
            "Not sent, its metadata could not be removed: damaged.png. Turn off Remove \
             picture metadata to send it as it is"
        );
    }
    // A picture of a kind that is no avatar either way.
    for (name, _, bytes) in crate::upload::tests::uncleanable() {
        let path = scratch.file(name, &bytes);
        for source in [in_memory(name, &bytes), Source::Path(path)] {
            let refused = prepare_avatar_upload(&client, source, Metadata::Remove).await;
            assert!(refused.is_err(), "{name}");
        }
    }
}
