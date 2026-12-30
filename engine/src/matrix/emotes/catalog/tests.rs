use super::{CustomEmoji, EmoteCatalog, EmotePack, StickerItem, merge_packs};
use crate::matrix::emotes::MAX_PACKS;

#[test]
fn the_catalog_lists_each_shortcode_and_each_sticker_once() {
    let pack = |id: &str, url: &str| EmotePack {
        id: id.into(),
        name: id.into(),
        emojis: vec![CustomEmoji {
            shortcode: "blob".into(),
            url: url.into(),
            body: None,
            pack_name: id.into(),
        }],
        stickers: vec![StickerItem {
            shortcode: "blob".into(),
            name: "Blob".into(),
            url: url.into(),
            pack_name: id.into(),
            dimensions: None,
            size: None,
            mime: None,
        }],
        ..EmotePack::default()
    };
    let catalog = EmoteCatalog {
        packs: vec![
            pack("mine", "mxc://example.org/a"),
            pack("room", "mxc://example.org/b"),
            pack("again", "mxc://example.org/a"),
        ],
    };
    let emojis: Vec<_> = catalog.emojis().map(|e| e.url.as_str()).collect();
    assert_eq!(emojis, ["mxc://example.org/a"]);
    let stickers: Vec<_> = catalog
        .stickers()
        .iter()
        .map(|s| s.pack_name.as_str())
        .collect();
    assert_eq!(stickers, ["mine", "room"]);
}

#[test]
fn merge_packs_orders_prefers_sdk_on_clash_and_caps_at_max() {
    let mk = |id: &str, name: &str, stable: bool| EmotePack {
        id: id.into(),
        name: name.into(),
        room_id: stable.then(|| id.split('|').next().unwrap_or(id).to_owned()),
        state_key: stable.then(|| id.split('|').nth(1).unwrap_or("").to_owned()),
        is_enabled_globally: false,
        ..EmotePack::default()
    };

    let user = mk("user", "Personal", false);
    let sdk = vec![
        mk("!a:example.org|shared", "SDK Shared", true),
        mk("!b:example.org|space", "SDK Space", true),
    ];
    let legacy = vec![
        mk("!a:example.org|shared", "Legacy Shared", false),
        mk("!c:example.org|legacy", "Legacy Distinct", false),
    ];

    let catalog = merge_packs(Some(user), sdk, legacy);
    let names: Vec<&str> = catalog.packs.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["Personal", "SDK Shared", "SDK Space", "Legacy Distinct"]
    );
    assert!(catalog.packs[1].global_target().is_some());
    assert!(catalog.packs[3].global_target().is_none());

    // Capped at MAX_PACKS (24).
    let many_sdk: Vec<_> = (0..30)
        .map(|i| mk(&format!("!r{i}:example.org|k"), &format!("P{i}"), true))
        .collect();
    let capped = merge_packs(Some(mk("user", "Personal", false)), many_sdk, Vec::new());
    assert_eq!(capped.packs.len(), MAX_PACKS);
    assert_eq!(capped.packs[0].id, "user");
}
