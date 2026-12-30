use super::{BY_EXTENSION, avatar_type, download_mime, picture_type, safe_download_mime};
use crate::images::{MAX_DECODE_SIDE, human_size_up};
use crate::picture_metadata::Metadata;
use crate::upload::prepare_known;
use crate::upload::tests::png;

/// An avatar from bytes is checked as one from a path is: a picture this app can
/// read, by its content, within the server's limit.
#[test]
fn avatars_from_bytes_must_be_readable_pictures_within_the_limit() {
    let picture = png(64, 40);
    assert_eq!(avatar_type("me.png", &picture, None), Ok("image/png"));
    // Called a picture, typed as one, and none.
    assert_eq!(
        avatar_type("me.png", b"just some text", None).unwrap_err(),
        "me.png is not a supported image"
    );
    // Begins as a picture, but its header does not decode.
    let mut broken = picture[..8].to_vec();
    broken.extend_from_slice(b"this is no header at all");
    assert_eq!(picture_type(&broken), None);
    assert_eq!(
        avatar_type("cut.png", &broken, None).unwrap_err(),
        "cut.png is not a supported image"
    );
    // Larger than the server takes.
    assert_eq!(
        avatar_type("me.png", &picture, Some(100)).unwrap_err(),
        format!(
            "me.png is too large: {}, the server takes up to 100 B",
            human_size_up(picture.len() as u64)
        )
    );
    // Wider than any picture this app decodes, as for a file to send.
    let wide = png(MAX_DECODE_SIDE + 1, 2);
    assert!(avatar_type("wide.png", &wide, None).is_err());
}

/// Whether a download of this type is inert: no page that can run script. A check of
/// its own, apart from [`safe_download_mime`]'s list of what is not, so that a type
/// added to the app is looked at before it can be downloaded.
fn inert(mime: &str) -> bool {
    let Some((kind, subtype)) = mime.split_once('/') else {
        return false;
    };
    const MARKUP: [&str; 8] = [
        "html",
        "xhtml",
        "xml",
        "svg",
        "xsl",
        "xslt",
        "javascript",
        "ecmascript",
    ];
    // By its words: "openxmlformats" is no XML that a browser shows.
    let subtype = subtype.to_ascii_lowercase();
    let markup = subtype
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| MARKUP.contains(&word));
    match kind {
        "application" | "audio" | "video" | "image" => !markup,
        "text" => matches!(
            subtype.as_str(),
            "plain" | "csv" | "css" | "markdown" | "calendar"
        ),
        _ => false,
    }
}

#[test]
fn every_type_a_download_can_get_is_inert() {
    assert!(!inert("text/html") && !inert("image/svg+xml") && !inert("text/xsl"));
    assert!(!inert("application/x-javascript") && !inert("multipart/mixed"));
    // Every type by name, for content that is no picture.
    for (extension, _) in BY_EXTENSION {
        let mime = download_mime(&format!("file.{extension}"), b"some text", None);
        assert!(inert(&mime), "{extension}: {mime}");
    }
    // Every type a picture can be read as, whether or not it is read here.
    for format in image::ImageFormat::all() {
        let mime = format.to_mime_type();
        if mime.starts_with("image/") {
            let safe = safe_download_mime(mime.to_owned());
            assert!(inert(&safe), "{format:?}: {safe}");
        }
    }
    // And the pictures that are read here, by what they are.
    assert_eq!(download_mime("x", &png(4, 4), None), "image/png");
    // A sender's audio type of any word, and what is left: text or plain bytes.
    for hint in ["audio/html", "audio/xml", "audio/X-SVG", "audio/ogg"] {
        let mime = download_mime("voice", &[0, 1, 2, 3], Some(hint));
        assert!(inert(&mime), "{hint}: {mime}");
    }
    assert!(inert(&download_mime("notes", b"plain words", None)));
    assert!(inert(&download_mime("blob", &[0, 159, 146, 150], None)));
    assert!(!inert("application/X-JAVASCRIPT"));
}

/// For the files of programs: the bytes say what a file is, and its name nothing.
#[test]
fn a_file_whose_type_is_known_is_that_whatever_its_name_says() {
    let known = |name: &str, bytes: &[u8]| {
        let mime = crate::agent::filetype::of(bytes).mime;
        prepare_known(name.to_owned(), mime, bytes.to_vec(), Metadata::Keep, None).unwrap()
    };
    let large = png(1200, 700);
    let made = known("notes.txt", &large);
    assert_eq!((made.mime.as_str(), &made.bytes), ("image/png", &large));
    let picture = made.picture.unwrap();
    assert_eq!((picture.width, picture.height), (1200, 700));
    assert!(picture.thumbnail.is_some() && picture.blurhash.is_some());
    // The app asks the name of what it cannot read as a picture; here it is not
    // asked.
    for name in ["a.png", "a.html", "a.svg", "a.mp4"] {
        let made = known(name, b"<svg onload='x'/> just text");
        assert_eq!(made.mime, "text/plain", "{name}");
        assert!(made.picture.is_none() && made.video.is_none());
    }
    // One that is larger than the server takes is refused by the same words.
    let refused = prepare_known(
        "a.txt".into(),
        "text/plain",
        vec![b'x'; 20],
        Metadata::Keep,
        Some(10),
    );
    assert!(refused.is_err_and(|why| why.told().contains("a.txt is too large")));
}
