use super::{
    METADATA_STAYS, NotReady, picture_not_sent, too_large, too_large_for_limit, too_large_to_clean,
    too_large_to_send,
};
use crate::text::truncate;
use crate::upload::FALLBACK_LIMIT;

#[test]
fn size_limits() {
    assert_eq!(too_large("a", 10, Some(10)), None);
    assert_eq!(
        too_large("a.zip", 25_000_000, Some(20_000_000)).unwrap(),
        "a.zip is too large: 25 MB, the server takes up to 20 MB"
    );
    assert_eq!(too_large("a", FALLBACK_LIMIT, None), None);
    assert!(too_large("a", FALLBACK_LIMIT + 1, None).is_some());
}

/// The browser sends up to 100 MiB, on a phone as on a computer; a refusal says the
/// size, the limit and where to send it from instead.
#[test]
fn the_browser_sends_up_to_its_limit() {
    use crate::files::BROWSER_SEND_LIMIT;
    assert_eq!(BROWSER_SEND_LIMIT, 104_857_600);
    assert_eq!(too_large_to_send("a", BROWSER_SEND_LIMIT), None);
    assert_eq!(too_large_to_send("holiday.mp4", 80_000_000), None);
    assert!(too_large_to_send("a", BROWSER_SEND_LIMIT + 1).is_some());
    assert_eq!(
        too_large_to_send("film.mkv", 150_000_000).unwrap(),
        "film.mkv is 150 MB, too large to send from the browser (limit 104 MB). \
         Send it with the terminal app instead."
    );
    // At and just over the limit: the size never reads as the limit, nor less.
    assert_eq!(
        too_large_to_send("a.mkv", BROWSER_SEND_LIMIT + 1).unwrap(),
        "a.mkv is 105 MB, too large to send from the browser (limit 104 MB). \
         Send it with the terminal app instead."
    );
    assert_eq!(
        too_large_to_send("b.mkv", 105_000_000).unwrap(),
        "b.mkv is 105 MB, too large to send from the browser (limit 104 MB). \
         Send it with the terminal app instead."
    );
    // So does the browser's other limit, and the server's.
    assert_eq!(
        too_large_for_limit("c.mkv", 250_000_001, 250_000_000).unwrap(),
        "c.mkv is too large: 251 MB, the browser takes up to 250 MB"
    );
    assert_eq!(
        too_large("d.zip", 20_971_521, Some(20_971_520)).unwrap(),
        "d.zip is too large: 21 MB, the server takes up to 20 MB"
    );
    assert_eq!(
        too_large("e.zip", FALLBACK_LIMIT + 1, None).unwrap(),
        "e.zip is too large: 101 MB, and the server's limit is not known \
         (up to 100 MB is tried)"
    );
}

/// A long name does not push what to do about it out of the words, and neither they
/// nor the name get into a log.
#[test]
fn a_refused_picture_is_named_in_short_and_never_in_a_log() {
    let name = format!("{}.heic", "secret-place ".repeat(30));
    let refused = NotReady::Metadata(name.clone());
    assert_eq!(format!("{refused:?}"), "NotReady::Metadata");
    assert_eq!(
        format!("{:?}", NotReady::from(format!("{name} is too large"))),
        "NotReady::Reason"
    );
    let told = refused.told();
    assert!(crate::text::width(&told) < 160, "{told}");
    assert!(told.ends_with("Turn off Remove picture metadata to send it as it is"));
    assert_eq!(
        picture_not_sent("huge.png", &too_large_to_clean()),
        "Not sent, too large for the browser to remove its metadata (over 20 MB): huge.png. \
         Turn off Remove picture metadata to send it as it is"
    );
    // What a phone's one line of it says, however long the name is.
    for why in [METADATA_STAYS, &too_large_to_clean()] {
        let told = picture_not_sent(&"long".repeat(30), why);
        let line = truncate(&told, 38);
        assert!(line.starts_with("Not sent, "), "{line}");
        assert!(
            line.contains("metadata") || line.contains("too large"),
            "{line}"
        );
    }
}
