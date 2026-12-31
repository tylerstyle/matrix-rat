use crate::images::{Graphics, ImageStore};
use crate::model::demo_rooms;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::build_rows;

/// The name filled the line, and why there is no picture fell off its end: it looked like a file
/// that somebody had sent.
#[test]
fn a_picture_that_could_not_be_loaded_says_so_however_long_its_name_is() {
    const LONG: &str = "Screenshot_20261231-104512_LineageOS_Home_of_the_phone.png";
    const REASONS: [&str; 3] = [
        "could not be loaded",
        "not a picture this app can read",
        "too large to show here",
    ];
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut cut = Vec::new();
    for sticker in [false, true] {
        for (reason, name) in REASONS
            .into_iter()
            // (The last two take no room at all.)
            .flat_map(|reason| [LONG, "a.png", "", "\u{200b}"].map(|name| (reason, name)))
        {
            let mut room = demo_rooms().remove(0);
            let mut message = room.messages[0].clone();
            message.html = None;
            message.file = None;
            message.body = name.to_owned();
            let mut image = crate::images::testing::remote_image("mxc://example.org/pic", None);
            image.name = name.to_owned();
            image.sticker = sticker;
            message.image = Some(image.clone());
            room.messages = vec![message];
            let mut images = ImageStore::new(Graphics::halfblocks());
            images.begin_frame();
            images.request(&image);
            images.on_loaded(&image.key, false, Err(reason.to_owned()));
            for columns in [20_usize, 36, 41, 80, 120] {
                let rows = build_rows(&room, columns, &theme, None, &images);
                let of_it: Vec<_> = rows
                    .iter()
                    .filter(|row| row.hits.iter().any(|hit| hit.2 == HitId::Image(0)))
                    .collect();
                let lines: Vec<String> = of_it.iter().map(|row| row.line.to_string()).collect();
                let shown = lines.iter().map(|line| line.trim()).collect::<Vec<_>>();
                // The beginning of the name says which one it is.
                let beginning = format!("🖼  {}", name.get(..5).unwrap_or(name));
                let named = shown[0].starts_with(beginning.trim_end());
                let too_wide = lines.iter().any(|line| crate::text::width(line) > columns);
                if !named || too_wide || !shown.join(" ").ends_with(reason) {
                    cut.push(format!("{columns} columns: {lines:?}"));
                }
                for (row, line) in of_it.iter().zip(&lines) {
                    let end = crate::text::width(line);
                    // All of it can be clicked to try again.
                    assert_eq!(usize::from(row.hits[0].1), end, "{lines:?}");
                }
                // A line of its own only where the two have no room together.
                if columns >= 41 && reason == REASONS[0] {
                    assert_eq!(lines.len(), 1, "{lines:?}");
                }
            }
        }
    }
    assert!(cut.is_empty(), "{}", cut.join("\n"));
}

/// What a received sticker takes in the timeline: the rows of a small picture and
/// no text; one line naming it when its picture cannot be read; and the line that
/// stands for it where pictures are off.
#[test]
fn a_sticker_is_a_small_picture_or_one_line_that_names_it() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    let mut sticker = room.messages[0].clone();
    sticker.id = "sticker".into();
    sticker.html = None;
    sticker.file = None;
    sticker.body = "[sticker] Waving crab".to_owned();
    let mut image = crate::images::testing::remote_image("mxc://example.org/crab", None);
    image.name = "Waving crab".to_owned();
    image.sticker = true;
    sticker.image = Some(image.clone());
    room.messages = vec![sticker];
    let rows_of = |images: &ImageStore| {
        let rows = build_rows(&room, 80, &theme, None, images);
        let pictures = rows.iter().filter(|row| row.image.is_some()).count();
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        (pictures, text)
    };
    let named = |text: &[String]| text.iter().any(|line| line.contains("Waving crab"));

    // Drawn, as coloured blocks or by the kitty protocol alike: the rows of a
    // sticker's box, a click on which opens it, and no line of text for it.
    for graphics in [Graphics::halfblocks(), crate::images::testing::kitty()] {
        let mut images = ImageStore::new(graphics);
        let (pictures, text) = rows_of(&images);
        assert_eq!(pictures, 7, "{text:?}");
        assert!(!named(&text), "{text:?}");
        // Once it is there, its own size is what counts.
        images.begin_frame();
        images.request(&image);
        images.on_loaded(
            &image.key,
            false,
            Ok(crate::images::testing::decoded(64, 64)),
        );
        let (pictures, text) = rows_of(&images);
        assert_eq!(pictures, 4, "{text:?}");
        assert!(!named(&text), "{text:?}");
    }

    // A picture that cannot be read: no rows are kept for it, one line says so.
    let mut images = ImageStore::new(Graphics::halfblocks());
    images.begin_frame();
    images.request(&image);
    images.on_loaded(
        &image.key,
        false,
        Err("not a picture this app can read".to_owned()),
    );
    let (pictures, text) = rows_of(&images);
    assert_eq!(pictures, 0);
    assert!(
        text.iter()
            .any(|line| line.contains("🖼  Waving crab — not a picture this app can read")),
        "{text:?}"
    );
    assert!(
        !text.iter().any(|line| line.contains("[sticker]")),
        "{text:?}"
    );

    // Pictures off: the line that stands for it.
    let (pictures, text) = rows_of(&ImageStore::new(Graphics::off()));
    assert_eq!(pictures, 0);
    assert!(
        text.iter()
            .any(|line| line.contains("[sticker] Waving crab")),
        "{text:?}"
    );
}
