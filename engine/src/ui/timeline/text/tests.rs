use crate::images::{Graphics, ImageStore};
use crate::model::demo_rooms;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::build_rows;
use crate::ui::timeline::tests::{by, row_text};

/// A row's spans were drawn by ratatui's `Line`, which moves on by `Span::width`:
/// after "لا" (two cells drawn, one column by that count) a link began a column
/// early, over the space before it and left of where its clicks were taken (found
/// in review).
#[test]
fn a_link_after_arabic_text_is_drawn_where_it_is_clicked() {
    let mut app = crate::app::App::demo();
    let open = app.open_index().expect("a room is open");
    let messages = &mut app.rooms[open].messages;
    messages.push(by(
        "@alice:example.org",
        "alice",
        "لا لا https://example.com/x and on",
    ));
    let msg = messages.len() - 1;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let link = app
        .hits
        .rect_of(HitId::Link(msg, 0))
        .expect("the link's place");
    let buffer = terminal.backend().buffer().clone();
    assert_eq!(
        row_text(&buffer, link.y, link.x, link.x + link.width),
        "https://example.com/x"
    );
    let before = row_text(&buffer, link.y, 0, link.x);
    assert!(before.ends_with("لا لا "), "{before:?}");
    let after = row_text(&buffer, link.y, link.x + link.width, 80);
    assert!(after.starts_with(" and on"), "{after:?}");
}

#[test]
fn playable_media_and_location_rows() {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;

    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);

    let mut voice = room.messages[0].clone();
    voice.body = "🎤 note.ogg · 0:12 · 2 kB\n▁▃▆█".to_owned();
    voice.file = Some(crate::model::Attachment {
        key: "mxc://example.org/v".into(),
        name: "note.ogg".into(),
        size: Some(2000),
        kind: crate::model::MediaKind::Voice,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/v").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });

    let mut video = room.messages[0].clone();
    video.id = "vid".into();
    video.body = "🎞  clip.mp4 · 1:05 · 4 MB".to_owned();
    video.file = Some(crate::model::Attachment {
        key: "mxc://example.org/vid".into(),
        name: "clip.mp4".into(),
        size: Some(4_000_000),
        kind: crate::model::MediaKind::Video,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/vid").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    let thumb_key = "mxc://example.org/vthumb";
    video.image = Some(crate::images::testing::remote_image(
        thumb_key,
        Some((320, 180)),
    ));

    let mut loc = room.messages[0].clone();
    loc.id = "loc".into();
    loc.body = "📍 Big Ben · geo:51.5074,-0.1278".to_owned();

    room.messages = vec![voice, video, loc];
    for max in [12, 24, 60] {
        let rows = build_rows(&room, max, &theme, None, &images);
        for row in &rows {
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
        }
    }
    let rows = build_rows(&room, 60, &theme, None, &images);
    let text: Vec<String> = rows.iter().map(|r| r.line.to_string()).collect();
    assert!(
        text.iter()
            .any(|l| l.contains("▶ 🎤 note.ogg · 0:12 · 2 kB")),
        "{text:?}"
    );
    assert!(text.iter().any(|l| l.contains("▁▃▆█")), "{text:?}");
    // Video with thumbnail keeps BOTH thumbnail rows and the summary row.
    assert!(rows.iter().any(|r| r.source == 1 && r.image.is_some()));
    assert!(
        text.iter()
            .any(|l| l.contains("▶ 🎞  clip.mp4 · 1:05 · 4 MB")),
        "{text:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::PlayMedia(0)))
    );
    assert!(
        rows.iter()
            .any(|r| r.hits.iter().any(|h| h.2 == HitId::Link(2, 0)))
    );
}
