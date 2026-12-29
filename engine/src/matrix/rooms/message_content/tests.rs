/// The picker's choice becomes an `m.sticker` event: the pack's address and what
/// it says about the file, with the name, made safe, as the event's text.
#[test]
fn a_sticker_of_a_pack_becomes_a_sticker_event() {
    use matrix_sdk::ruma::events::sticker::StickerMediaSource;

    let url = "mxc://example.org/crab";
    let content = crate::matrix::rooms::sticker_content(
        "Waving crab",
        url.to_owned(),
        Some((128, 96)),
        Some(4096),
        Some("image/gif".to_owned()),
    )
    .unwrap();
    assert_eq!(content.body, "Waving crab");
    assert!(matches!(&content.source, StickerMediaSource::Plain(sent) if sent.as_str() == url));
    let sent = serde_json::to_value(&content).unwrap();
    assert_eq!(sent["body"], "Waving crab");
    assert_eq!(sent["url"], url);
    assert_eq!(sent["info"]["w"], 128);
    assert_eq!(sent["info"]["h"], 96);
    assert_eq!(sent["info"]["size"], 4096);
    assert_eq!(sent["info"]["mimetype"], "image/gif");

    // A pack that says nothing about the file, or a size no event can hold: the
    // sticker goes without them.
    let bare =
        crate::matrix::rooms::sticker_content("crab", url.to_owned(), None, Some(u64::MAX), None)
            .unwrap();
    assert!(bare.info.width.is_none() && bare.info.height.is_none());
    assert!(bare.info.size.is_none() && bare.info.mimetype.is_none());

    // The name is the pack's, which someone else may have written.
    let hostile = crate::matrix::rooms::sticker_content(
        "crab\u{1b}[2J\r\nsecond\u{202e}",
        url.to_owned(),
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(hostile.body, "crab[2J second");

    // What is no `mxc://` address is not sent.
    for bad in ["", "mxc://", "https://example.org/crab", "example.org/crab"] {
        assert!(
            crate::matrix::rooms::sticker_content("crab", bad.to_owned(), None, None, None)
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn outgoing_notice_builds_m_notice_plain_and_html() {
    use matrix_sdk::ruma::events::room::message::MessageType;

    let plain = crate::matrix::rooms::content(&crate::format::parse("/notice server ok")).unwrap();
    assert!(
        matches!(plain.msgtype, MessageType::Notice(ref n) if n.body == "server ok" && n.formatted.is_none()),
        "{plain:?}"
    );
    let html =
        crate::matrix::rooms::content(&crate::format::parse("/notice **deploy** done")).unwrap();
    assert!(
        matches!(
            html.msgtype,
            MessageType::Notice(ref n)
                if n.body == "**deploy** done"
                    && n.formatted.as_ref().is_some_and(|f| f.body.contains("<strong>deploy</strong>"))
        ),
        "{html:?}"
    );
}
