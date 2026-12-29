use matrix_sdk::ruma::events::room::message::MessageType;

use super::content_of;

/// A text is sent with the app's Markdown, and a leading slash is text.
#[test]
fn a_text_is_sent_with_markdown_and_without_slash_commands() {
    let sent = |text: &str| match content_of(text).expect("a message").msgtype {
        MessageType::Text(text) => (text.body, text.formatted.map(|html| html.body)),
        other => panic!("not a text: {other:?}"),
    };
    let (body, html) = sent("**done** with /etc/hosts");
    assert_eq!(body, "**done** with /etc/hosts");
    let html = html.expect("formatted");
    assert!(html.contains("<strong>done</strong>"), "{html}");
    // Not an emote, and not refused as an unknown command.
    assert_eq!(sent("/me waves").0, "/me waves");
    assert_eq!(sent("/unknown thing").0, "/unknown thing");
    assert_eq!(sent("plain words"), ("plain words".to_owned(), None));
}
