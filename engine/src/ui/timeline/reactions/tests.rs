use std::collections::BTreeSet;

use super::reaction_label;
use crate::images::{Graphics, ImageStore};
use crate::matrix::EmoteCatalog;
use crate::model::{Message, MsgKind, demo_rooms};
use crate::rich;
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::timeline::lay::{EmoteView, Layout, build_layout, build_rows};
use crate::ui::timeline::tests::{BLOB, PARTY};

#[test]
fn custom_emoji_reactions_show_their_shortcode_never_their_address() {
    use crate::matrix::{CustomEmoji, EmotePack};
    use crate::model::Reaction;
    let emotes = EmoteCatalog {
        packs: vec![EmotePack {
            id: "user".into(),
            name: "Mine".into(),
            emojis: vec![CustomEmoji {
                shortcode: "blobcat".into(),
                url: "mxc://example.org/blobcat".into(),
                body: None,
                pack_name: "Mine".into(),
            }],
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    assert_eq!(reaction_label("👍", &emotes), "👍");
    assert_eq!(
        reaction_label("mxc://example.org/blobcat", &emotes),
        ":blobcat:"
    );
    assert_eq!(
        reaction_label(" MXC://example.org/other", &emotes),
        rich::EMOTICON_PLACEHOLDER
    );

    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![Message {
        body: "hello".into(),
        reactions: [
            "mxc://example.org/blobcat",
            "mxc://example.org/unknown",
            "🐀",
        ]
        .into_iter()
        .map(|key| Reaction {
            key: key.into(),
            count: 2,
            own: false,
            failed: false,
        })
        .collect(),
        ..Message::default()
    }];
    let images = ImageStore::new(Graphics::halfblocks());
    let view = EmoteView {
        catalog: &emotes,
        ignored: &BTreeSet::new(),
    };
    let text: String = build_layout(&room, 60, &theme, None, &images, None, &view)
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect();
    assert!(text.contains(" :blobcat: 2 "), "{text}");
    assert!(text.contains(" :?: 2 "), "{text}");
    assert!(text.contains(" 🐀 2 "), "{text}");
    assert!(!text.contains("mxc"), "{text}");
}

/// A message from `sender` with a custom emoji in its text (inside `<span>` and
/// `</span>`, if given), and a reaction made with another.
fn emoji_message(sender: &str, around: (&str, &str)) -> Message {
    use crate::model::Reaction;
    Message {
        body: "hi :blob: there".into(),
        html: Some(format!(
            "hi {}<img data-mx-emoticon src=\"{BLOB}\" alt=\":blob:\">{} there",
            around.0, around.1
        )),
        sender_id: Some(sender.into()),
        reactions: vec![Reaction {
            key: PARTY.into(),
            count: 2,
            own: false,
            failed: false,
        }],
        ..Message::default()
    }
}

fn emoji_layout(
    message: Message,
    images: &ImageStore,
    ignored: &BTreeSet<String>,
    revealed: Option<usize>,
) -> (Layout, String) {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![message];
    let view = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored,
    };
    let layout = build_layout(&room, 60, &theme, revealed, images, None, &view);
    let text = layout
        .rows
        .iter()
        .map(|row| row.line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    (layout, text)
}

/// Where pictures are painted: row, column and address.
fn spots(layout: &Layout) -> Vec<(usize, u16, &str)> {
    layout
        .rows
        .iter()
        .enumerate()
        .flat_map(|(n, row)| row.emotes.iter().map(move |s| (n, s.col, s.url.as_str())))
        .collect()
}

#[test]
fn custom_emoji_take_two_cells_once_their_picture_is_there() {
    use crate::images::testing::{decoded, kitty};
    let nobody = BTreeSet::new();
    let message = || emoji_message("@alice:example.org", ("", ""));
    let mut images = ImageStore::new(kitty());

    // Not there yet: their names, as before, and both are wanted.
    let (layout, text) = emoji_layout(message(), &images, &nobody, None);
    assert!(text.contains("  hi :blob: there"), "{text}");
    assert!(text.contains("   :?: 2 "), "{text}");
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );
    assert!(spots(&layout).is_empty());

    // There: two cells each, in the text and on the reaction, painted over.
    images.begin_frame();
    images.request_emotes([BLOB, PARTY]);
    images.on_emote(BLOB, Ok(decoded(64, 64)));
    images.on_emote(PARTY, Ok(decoded(64, 64)));
    let (layout, text) = emoji_layout(message(), &images, &nobody, None);
    let lines: Vec<&str> = text.lines().collect();
    let row = lines.iter().position(|l| l.contains("hi")).unwrap();
    let chips = lines.iter().position(|l| l.contains(" 2 ")).unwrap();
    assert_eq!(lines[row].trim_end(), "  hi    there");
    assert_eq!(lines[chips].trim_end(), "      2");
    assert_eq!(spots(&layout), [(row, 5, BLOB), (chips, 3, PARTY)]);
    assert!(!text.contains("blob") && !text.contains(":?:"), "{text}");

    // One that failed keeps its name.
    let mut failed = ImageStore::new(kitty());
    failed.begin_frame();
    failed.request_emotes([BLOB]);
    failed.on_emote(BLOB, Err("could not be loaded".into()));
    let (layout, text) = emoji_layout(message(), &failed, &nobody, None);
    assert!(text.contains("hi :blob: there"), "{text}");
    assert!(spots(&layout).is_empty());

    // Without kitty's protocol, or with pictures off: names, and nothing wanted.
    for graphics in [Graphics::halfblocks(), Graphics::off()] {
        let images = ImageStore::new(graphics);
        let (layout, text) = emoji_layout(message(), &images, &nobody, None);
        assert!(text.contains("hi :blob: there"), "{text}");
        assert!(layout.emote_wants.is_empty());
        assert!(spots(&layout).is_empty());
    }
}

#[test]
fn a_reaction_chip_too_wide_for_the_pane_shows_its_name_cut_short() {
    use crate::images::testing::{decoded, kitty};
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut images = ImageStore::new(kitty());
    images.begin_frame();
    images.request_emotes([PARTY]);
    images.on_emote(PARTY, Ok(decoded(64, 64)));
    let mut room = demo_rooms().remove(0);
    let mut message = emoji_message("@alice:example.org", ("", ""));
    message.reactions[0].count = 1_234_567_890;
    room.messages = vec![message];
    let nobody = BTreeSet::new();
    let view = EmoteView {
        catalog: &EmoteCatalog::default(),
        ignored: &nobody,
    };
    let chip = |layout: &Layout| -> (String, usize) {
        let row = layout
            .rows
            .iter()
            .find(|row| row.hits.iter().any(|hit| hit.2 == HitId::Reaction(0, 0)))
            .expect("a chip");
        (row.line.to_string(), row.emotes.len())
    };
    // Twelve columns for the chip; with the picture it would take fifteen.
    let (text, pictures) = chip(&build_layout(&room, 14, &theme, None, &images, None, &view));
    assert!(text.trim_start().starts_with(":?: 123"), "{text:?}");
    assert_eq!(pictures, 0);
    // With room enough, the picture.
    let (text, pictures) = chip(&build_layout(&room, 17, &theme, None, &images, None, &view));
    assert_eq!(text.trim(), "1234567890", "{text:?}");
    assert_eq!(pictures, 1);
}

#[test]
fn hidden_messages_and_ignored_people_fetch_no_emoji_pictures() {
    use crate::images::testing::kitty;
    let images = ImageStore::new(kitty());
    let nobody = BTreeSet::new();
    let alice = "@alice:example.org";

    // Under a spoiler: only once the message is uncovered. The reaction is not
    // covered by it.
    let spoiler = || emoji_message(alice, ("<span data-mx-spoiler>", "</span>"));
    let (layout, text) = emoji_layout(spoiler(), &images, &nobody, None);
    assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
    assert!(!text.contains("blob"), "{text}");
    let (layout, _) = emoji_layout(spoiler(), &images, &nobody, Some(0));
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );

    // Under a spoiler inside a table cell: hidden until uncovered too.
    let table_spoiler = || {
        emoji_message(
            alice,
            (
                "<table><tr><th>Note</th></tr><tr><td><span data-mx-spoiler>",
                "</span></td></tr></table>",
            ),
        )
    };
    let (layout, text) = emoji_layout(table_spoiler(), &images, &nobody, None);
    assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
    assert!(!text.contains("blob"), "{text}");
    let (layout, _) = emoji_layout(table_spoiler(), &images, &nobody, Some(0));
    assert_eq!(
        layout.emote_wants,
        [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
    );

    // Deleted, or not decrypted (its reactions are still there): nothing.
    for kind in [MsgKind::Redacted, MsgKind::Undecryptable] {
        let hidden = Message {
            kind,
            ..emoji_message(alice, ("", ""))
        };
        assert!(
            emoji_layout(hidden, &images, &nobody, None)
                .0
                .emote_wants
                .is_empty(),
            "{kind:?}"
        );
    }

    // From someone ignored: nothing either.
    let ignored = BTreeSet::from([alice.to_owned()]);
    let (layout, _) = emoji_layout(emoji_message(alice, ("", "")), &images, &ignored, None);
    assert!(layout.emote_wants.is_empty());
}

/// The ✕ of a reaction of ours that could not be sent is red on the chip's own
/// background, not a hole in the chip.
#[test]
fn a_failed_reaction_chip_keeps_its_background() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let images = ImageStore::new(Graphics::halfblocks());
    let mut room = demo_rooms().remove(0);
    room.messages = vec![Message {
        body: "Ship it".into(),
        own: true,
        reactions: vec![crate::model::Reaction {
            key: "👍".into(),
            count: 1,
            own: true,
            failed: true,
        }],
        ..Message::default()
    }];
    let rows = build_rows(&room, 40, &theme, None, &images);
    let chip = rows
        .iter()
        .flat_map(|row| &row.line.spans)
        .find(|span| span.content == "✕")
        .expect("the chip's ✕");
    let own = theme.style(Role::ReactionOwn);
    assert_eq!(chip.style, own.patch(theme.style(Role::Error)));
    assert_eq!(chip.style.bg, own.bg);
    assert_eq!(chip.style.fg, theme.style(Role::Error).fg);
}
