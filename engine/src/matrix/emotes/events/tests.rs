use matrix_sdk::ruma::events::SyncStateEvent;
use matrix_sdk::ruma::events::room::image_pack::RoomImagePackEventContent;
use matrix_sdk_ui::image_packs::ImagePack;
use serde_json::{Value, json};

use super::{
    MAX_IMAGES_PER_PACK, MAX_MXC_LEN, MAX_NAME_WIDTH, MAX_SHORTCODE_LEN, convert_sdk_pack,
    is_valid_mxc, parse_emote_rooms_json, parse_pack_json, parse_raw_room_image_pack,
    reaction_shortcode,
};
use crate::matrix::emotes::tests::assert_tame;
use crate::matrix::emotes::{EmoteCatalog, EmotePack};
use crate::text::sanitize_line;

#[test]
fn packs_are_read_with_their_usage_and_debug_shows_nothing_private() {
    let raw = json!({
        "pack": {
            "display_name": "Ferris & Friends",
            "usage": ["emoticon", "sticker"]
        },
        "images": {
            "crab_happy": {
                "url": "mxc://example.org/crab1",
                "body": "Happy Ferris",
                "usage": ["emoticon"],
                "info": { "w": 64, "h": 64, "size": 2048, "mimetype": "image/png" }
            },
            "crab_wave": {
                "url": "mxc://example.org/crab2",
                "body": "Waving Ferris",
                "usage": ["sticker"],
                "info": { "w": 256, "h": 256, "size": 12345, "mimetype": "image/webp" }
            },
            "crab_both": {
                "url": "mxc://example.org/crab3"
            },
            "bad url": {
                "url": "https://evil.example/x.png"
            }
        }
    });

    let pack = parse_pack_json(&raw, "Fallback", "room1:main").expect("valid pack");
    assert_eq!(pack.name, "Ferris & Friends");
    assert_eq!(pack.emojis.len(), 2);
    assert_eq!(pack.stickers.len(), 2);
    assert_eq!(pack.emojis[0].shortcode, "crab_both");
    assert_eq!(pack.emojis[1].shortcode, "crab_happy");
    assert_eq!(pack.stickers[1].shortcode, "crab_wave");
    assert_eq!(pack.stickers[1].name, "Waving Ferris");
    assert_eq!(pack.stickers[1].dimensions, Some((256, 256)));
    assert_eq!(pack.stickers[1].size, Some(12345));
    assert_eq!(pack.stickers[1].mime.as_deref(), Some("image/webp"));

    let catalog = EmoteCatalog { packs: vec![pack] };
    assert_eq!(
        catalog.shortcode_for_url("mxc://example.org/crab1"),
        Some("crab_happy")
    );
    // A picture that is only a sticker still has a name for reactions.
    assert_eq!(
        catalog.shortcode_for_url("mxc://example.org/crab2"),
        Some("crab_wave")
    );
    assert_eq!(catalog.shortcode_for_url("mxc://example.org/nope"), None);

    let dbg = format!(
        "{catalog:?} {:?} {:?} {:?}",
        catalog.packs[0], catalog.packs[0].emojis[0], catalog.packs[0].stickers[0]
    );
    assert!(!dbg.contains("Ferris"), "debug leaked pack name: {dbg}");
    assert!(
        !dbg.contains("crab"),
        "debug leaked a shortcode or address: {dbg}"
    );
    assert!(!dbg.contains("room1"), "debug leaked the pack id: {dbg}");

    let stable = EmotePack {
        id: "!secretroom:example.org|secret_key".into(),
        name: "Secret Pack Name".into(),
        room_id: Some("!secretroom:example.org".into()),
        state_key: Some("secret_key".into()),
        is_enabled_globally: true,
        ..EmotePack::default()
    };
    let stable_dbg = format!("{stable:?}");
    assert!(stable_dbg.contains("stable: true"), "{stable_dbg}");
    assert!(
        stable_dbg.contains("is_enabled_globally: true"),
        "{stable_dbg}"
    );
    assert!(!stable_dbg.contains("secretroom"), "{stable_dbg}");
    assert!(!stable_dbg.contains("secret_key"), "{stable_dbg}");
    assert!(!stable_dbg.contains("Secret Pack Name"), "{stable_dbg}");
}

#[test]
fn pack_rooms_and_the_oldest_shortcode_form_are_read() {
    let rooms_json = json!({
        "rooms": {
            "!pack1:example.org": { "ponies": {}, "": {} },
            "not a room": { "": {} }
        }
    });
    let rooms = parse_emote_rooms_json(&rooms_json);
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].0, "!pack1:example.org");
    assert_eq!(rooms[0].1.len(), 2);

    let legacy = json!({
        "shortcodes": {
            "party_blob": "mxc://example.org/blob1"
        }
    });
    let pack = parse_pack_json(&legacy, "Personal", "user").expect("legacy pack");
    assert_eq!(pack.name, "Personal");
    assert_eq!(pack.emojis.len(), 1);
    assert_eq!(pack.emojis[0].shortcode, "party_blob");
    assert!(pack.stickers.is_empty());
}

#[test]
fn hostile_packs_are_cut_down_and_cleaned() {
    let mut images = serde_json::Map::new();
    for n in 0..MAX_IMAGES_PER_PACK + 50 {
        images.insert(
            format!("e{n:04}"),
            json!({ "url": format!("mxc://example.org/m{n}") }),
        );
    }
    let long = "x".repeat(MAX_SHORTCODE_LEN + 1);
    for (code, url) in [
        (long.as_str(), "mxc://example.org/long"),
        ("two words", "mxc://example.org/space"),
        (":colon:in:", "mxc://example.org/colon"),
        ("\u{200b}", "mxc://example.org/blank"),
        ("aaa_quote", "mxc://example.org/a\"b"),
        ("aaa_tag", "mxc://example.org/<b>"),
        ("aaa_noid", "mxc://example.org/"),
        ("aaa_noserver", "mxc:///media"),
    ] {
        images.insert(code.to_owned(), json!({ "url": url }));
    }
    images.insert(
        "aaa_ok".to_owned(),
        json!({
            "url": "mxc://example.org/ok",
            "body": "Line\none\u{1b}[31m",
            "info": { "mimetype": "image/png\"><script>" }
        }),
    );
    let raw = json!({
        "pack": { "display_name": format!("Evil\u{7}{}", "n".repeat(200)) },
        "images": images
    });
    let pack = parse_pack_json(&raw, "Fallback", "p").expect("pack");
    assert_eq!(pack.emojis.len(), MAX_IMAGES_PER_PACK);
    assert!(pack.name.starts_with("Eviln"), "{}", pack.name);
    assert!(crate::text::width(&pack.name) <= MAX_NAME_WIDTH);
    let ok = pack
        .stickers
        .iter()
        .find(|s| s.shortcode == "aaa_ok")
        .expect("the good one is kept");
    assert_eq!(ok.name, "Line one[31m");
    assert_eq!(ok.mime, None);
    for emoji in &pack.emojis {
        assert!(is_valid_mxc(&emoji.url), "{}", emoji.url);
        assert!(emoji.shortcode.len() <= MAX_SHORTCODE_LEN);
        assert!(!emoji.shortcode.contains([' ', ':']));
    }
}

/// `content` as a `m.room.image_pack` event of a room called "Room", read both ways: by
/// the SDK's type (`None` where that refuses the event), and by our own parser.
fn both_ways(content: &Value) -> (Option<Option<EmotePack>>, Option<EmotePack>) {
    use matrix_sdk::ruma::serde::Raw;

    let room = matrix_sdk::ruma::room_id!("!pack:example.org");
    let event = json!({
        "type": "m.room.image_pack",
        "state_key": "cats",
        "sender": "@alice:example.org",
        "origin_server_ts": 1_700_000_000_000u64,
        "event_id": "$pack:example.org",
        "content": content,
    })
    .to_string();
    let raw: Raw<SyncStateEvent<RoomImagePackEventContent>> =
        Raw::from_json_string(event.clone()).unwrap();
    let sdk = match raw.deserialize() {
        Ok(SyncStateEvent::Original(mut event)) => {
            // As the SDK does it, and we where we make one.
            let named = &mut event.content.pack.display_name;
            named.get_or_insert_with(|| "Room".to_owned());
            Some(convert_sdk_pack(&ImagePack {
                room_id: room.to_owned(),
                state_key: event.state_key,
                content: event.content,
                is_enabled_globally: false,
            }))
        }
        _ => None,
    };
    (sdk, parse_raw_room_image_pack(&event, room, "Room", false))
}

/// The pack that both ways make of `content`, the same one.
fn the_same_both_ways(content: &Value) -> Option<EmotePack> {
    let (sdk, ours) = both_ways(content);
    let sdk = sdk.expect("the SDK's type takes it");
    assert!(sdk == ours, "{sdk:?} is not {ours:?}: {content}");
    if let Some(pack) = &ours {
        assert_tame(pack);
    }
    ours
}

#[test]
fn a_pack_with_too_many_pictures_is_cut_the_same_both_ways() {
    // What cannot be used does not count, wherever it stands.
    let images: serde_json::Map<String, Value> = (0..MAX_IMAGES_PER_PACK * 2)
        .map(|n| {
            let media = if n % 4 == 0 { "" } else { "media" };
            let image = json!({ "url": format!("mxc://example.org/{media}") });
            (format!("e{n:04}"), image)
        })
        .collect();
    let usable = |n: &usize| !n.is_multiple_of(4);
    let last = (0..)
        .filter(usable)
        .nth(MAX_IMAGES_PER_PACK - 1)
        .map(|n: usize| format!("e{n:04}"));
    for (usage, emojis, stickers) in [
        (json!([]), true, true),
        (json!(["emoticon"]), true, false),
        (json!(["sticker"]), false, true),
    ] {
        let pack = json!({ "pack": { "usage": usage }, "images": images });
        let pack = the_same_both_ways(&pack).unwrap();
        let count = |there| if there { MAX_IMAGES_PER_PACK } else { 0 };
        assert_eq!(pack.emojis.len(), count(emojis));
        assert_eq!(pack.stickers.len(), count(stickers));
        let of_emojis = pack.emojis.last().map(|e| e.shortcode.clone());
        let of_stickers = pack.stickers.last().map(|s| s.shortcode.clone());
        assert_eq!(of_emojis.or(of_stickers), last);
    }
}

#[test]
fn long_and_odd_shortcodes_are_cleaned_or_left_out_the_same_both_ways() {
    let longest = "x".repeat(MAX_SHORTCODE_LEN);
    let longest_wide = "\u{e9}".repeat(MAX_SHORTCODE_LEN / 2);
    let codes = [
        (longest.as_str(), Some(longest.as_str())),
        (&format!("{longest}x"), None),
        (&longest_wide, Some(&longest_wide)),
        (&format!("{longest_wide}\u{e9}"), None),
        (":wrapped:", Some("wrapped")),
        (" around ", Some("around")),
        (":in:side:", None),
        ("two words", None),
        ("no\u{a0}break", None),
        ("a\ttab", None),
        ("a\nline", None),
        ("", None),
        (":::", None),
        ("\u{200b}", None),
        ("\u{2066}", None),
        ("bell\u{7}", Some("bell")),
        ("esc\u{1b}[31m", Some("esc[31m")),
        ("\u{202e}turned", Some("turned")),
    ];
    let images: serde_json::Map<String, Value> = codes
        .iter()
        .map(|(raw, _)| ((*raw).to_owned(), json!({ "url": "mxc://example.org/a" })))
        .collect();
    assert_eq!(images.len(), codes.len());
    let pack = the_same_both_ways(&json!({ "images": images })).unwrap();
    let mut expected: Vec<_> = codes.iter().filter_map(|(_, clean)| *clean).collect();
    let mut kept: Vec<_> = pack.emojis.iter().map(|e| e.shortcode.as_str()).collect();
    expected.sort_unstable();
    kept.sort_unstable();
    assert_eq!(kept, expected);
    // One alone that cannot be used makes no pack.
    for (raw, _) in codes.iter().filter(|(_, clean)| clean.is_none()) {
        let alone = json!({ "images": { *raw: { "url": "mxc://example.org/a" } } });
        assert!(the_same_both_ways(&alone).is_none());
    }
}

#[test]
fn pictures_without_a_plain_address_are_left_out_the_same_both_ways() {
    let start = "mxc://example.org/";
    let longest = format!("{start}{}", "a".repeat(MAX_MXC_LEN - start.len()));
    let images = json!({
        "good": { "url": "mxc://example.org/a-B_1" },
        "longest": { "url": longest },
        "bad_long": { "url": format!("{longest}a") },
        "bad_web": { "url": "https://example.org/a" },
        "bad_file": { "url": "file:///etc/passwd" },
        "bad_none": { "url": "" },
        "bad_media": { "url": start },
        "bad_server": { "url": "mxc:///a" },
        "bad_quote": { "url": "mxc://example.org/a\"onerror=\"x" },
        "bad_tag": { "url": "mxc://example.org/<b>" },
        "bad_path": { "url": "mxc://example.org/a/../b" },
        "bad_query": { "url": "mxc://example.org/a?b" },
        "bad_bidi": { "url": "mxc://example.org/a\u{202e}b" },
        "bad_control": { "url": "mxc://example.org/a\u{1b}[2J" },
    });
    let pack = the_same_both_ways(&json!({ "images": images })).unwrap();
    let kept = |codes: Vec<&str>| assert_eq!(codes, ["good", "longest"]);
    kept(pack.emojis.iter().map(|e| e.shortcode.as_str()).collect());
    kept(pack.stickers.iter().map(|s| s.shortcode.as_str()).collect());
}

#[test]
fn what_a_pack_says_of_itself_and_its_pictures_is_cleaned_the_same_both_ways() {
    let long = "n".repeat(10_000);
    let cut = format!("{}\u{2026}", "n".repeat(MAX_NAME_WIDTH - 1));
    let marks = format!("e{}", "\u{301}".repeat(5_000));
    for (raw, clean) in [
        ("Line\none\u{1b}[31m", Some("Line one[31m")),
        ("\u{202e}gnp.exe\u{2069}", Some("gnp.exe")),
        ("  room  ", Some("room")),
        ("\u{200b}\u{7}", None),
        ("", None),
        (&long, Some(cut.as_str())),
        (&marks, Some(sanitize_line(&marks).as_str())),
    ] {
        let content = json!({
            "pack": { "display_name": format!("P{raw}") },
            "images": { "code": { "url": "mxc://example.org/a", "body": raw } },
        });
        let pack = the_same_both_ways(&content).unwrap();
        assert!(pack.name.starts_with('P'));
        assert_eq!(pack.emojis[0].body.as_deref(), clean);
        assert_eq!(pack.stickers[0].name, clean.unwrap_or("code"));
    }

    let long_type = format!("image/{}", "x".repeat(58));
    for (info, dimensions, size, mime) in [
        (
            json!({ "w": 64, "h": 48, "size": 2048, "mimetype": "image/webp" }),
            Some((64, 48)),
            Some(2048),
            Some("image/webp"),
        ),
        (json!({ "w": 0, "h": 48, "size": 0 }), None, Some(0), None),
        (json!({ "w": 64 }), None, None, None),
        (
            json!({ "w": u32::MAX, "h": 1, "mimetype": long_type }),
            Some((u32::MAX, 1)),
            None,
            Some(long_type.as_str()),
        ),
        (
            // The largest number that ruma takes.
            json!({
                "w": u64::from(u32::MAX) + 1, "h": 1,
                "size": 9_007_199_254_740_991u64,
                "mimetype": format!("{long_type}x"),
            }),
            None,
            Some(9_007_199_254_740_991),
            None,
        ),
        (
            json!({ "mimetype": "image/png\"><script>" }),
            None,
            None,
            None,
        ),
        (json!({ "mimetype": "image/\u{202e}png" }), None, None, None),
        (json!({ "mimetype": "image/" }), None, None, None),
        (json!({ "mimetype": "picture" }), None, None, None),
    ] {
        let image = json!({ "url": "mxc://example.org/a", "info": info });
        let pack = the_same_both_ways(&json!({ "images": { "code": image } })).unwrap();
        let sticker = &pack.stickers[0];
        assert_eq!(sticker.dimensions, dimensions, "{info}");
        assert_eq!(sticker.size, size, "{info}");
        assert_eq!(sticker.mime.as_deref(), mime, "{info}");
    }

    for (usage, expected) in [
        (json!([]), (1, 1)),
        (json!(["org.example.other"]), (1, 1)),
        (json!(["emoticon"]), (1, 0)),
        (json!(["sticker", "org.example.other"]), (0, 1)),
        (json!(["emoticon", "sticker"]), (1, 1)),
    ] {
        let content = json!({
            "pack": { "usage": usage },
            "images": { "code": { "url": "mxc://example.org/a" } },
        });
        let pack = the_same_both_ways(&content).unwrap();
        assert_eq!((pack.emojis.len(), pack.stickers.len()), expected);
    }
}

/// One bad entry, and the SDK's type refuses the whole pack: then our own parser
/// leaves out that entry alone.
#[test]
fn what_the_sdks_type_refuses_is_read_picture_by_picture() {
    let url = "mxc://example.org/a";
    type Rest = (Option<(u32, u32)>, Option<u64>);
    let cases: [(Value, Option<Rest>); 14] = [
        (
            json!({ "url": url, "info": { "w": -5, "h": 9, "size": 7 } }),
            Some((None, Some(7))),
        ),
        (
            json!({ "url": url, "info": { "w": 5, "h": 9, "size": -7 } }),
            Some((Some((5, 9)), None)),
        ),
        (
            json!({ "url": url, "info": { "w": 5.5, "h": 9 } }),
            Some((None, None)),
        ),
        (
            json!({ "url": url, "info": { "w": 1e300, "h": 9, "size": 1e300 } }),
            Some((None, None)),
        ),
        (
            // Ruma's numbers end before this one, ours do not.
            json!({ "url": url, "info": { "size": 9_007_199_254_740_992u64 } }),
            Some((None, Some(9_007_199_254_740_992))),
        ),
        (
            json!({ "url": url, "info": { "w": "5", "h": "9", "size": "7" } }),
            Some((None, None)),
        ),
        (
            json!({ "url": url, "info": { "mimetype": ["image/png"] } }),
            Some((None, None)),
        ),
        (json!({ "url": url, "info": "none" }), Some((None, None))),
        (json!({ "url": url, "body": 7 }), Some((None, None))),
        (json!({ "url": 7 }), None),
        (json!({ "body": "no address" }), None),
        (json!({}), None),
        (json!("a string"), None),
        (json!(null), None),
    ];
    for (image, rest) in cases {
        let content = json!({ "images": {
            "bad": image,
            "good": { "url": "mxc://example.org/good" },
        } });
        let (sdk, ours) = both_ways(&content);
        assert!(sdk.is_none(), "the SDK's type takes {image}");
        let ours = ours.unwrap();
        assert_tame(&ours);
        assert_eq!(ours.name, "Room");
        assert_eq!(ours.stickers.last().unwrap().shortcode, "good");
        let bad = ours.stickers.iter().find(|s| s.shortcode == "bad");
        if let Some(bad) = bad {
            assert_eq!((bad.name.as_str(), &bad.mime), ("bad", &None));
        }
        assert_eq!(bad.map(|s| (s.dimensions, s.size)), rest, "{image}");
    }
    // Neither makes a pack of what holds no picture.
    for nothing in [json!({}), json!({ "images": 7 }), json!({ "images": [] })] {
        assert!(matches!(both_ways(&nothing), (None, None)), "{nothing}");
    }
}

#[test]
fn the_two_ways_differ_in_the_usage_of_one_picture_and_in_names() {
    let read = |content: Value| {
        let (sdk, ours) = both_ways(&content);
        (sdk.unwrap().unwrap(), ours.unwrap())
    };
    let image = json!({ "url": "mxc://example.org/a" });

    // The stable event knows a usage of the pack alone.
    let (sdk, ours) = read(json!({
        "pack": { "usage": ["emoticon"] },
        "images": { "a": { "url": "mxc://example.org/a", "usage": ["sticker"] } },
    }));
    assert_eq!((sdk.emojis.len(), sdk.stickers.len()), (1, 0));
    assert_eq!((ours.emojis.len(), ours.stickers.len()), (0, 1));

    // A name that shows nothing is one for the SDK, which then does not take the room's.
    let (sdk, ours) = read(json!({
        "pack": { "display_name": "\u{200b}" },
        "images": { "a": image },
    }));
    assert_eq!((sdk.name.as_str(), ours.name.as_str()), ("Pack", "Room"));

    // In the older events the name can be under another key.
    let (sdk, ours) = read(json!({ "pack": { "name": "Old" }, "images": { "a": image } }));
    assert_eq!((sdk.name.as_str(), ours.name.as_str()), ("Room", "Old"));
}

/// The oldest form has the same limits as the others.
#[test]
fn hostile_packs_of_the_oldest_form_are_cut_down_too() {
    let mut codes: serde_json::Map<String, Value> = (0..MAX_IMAGES_PER_PACK + 50)
        .map(|n| (format!("e{n:04}"), json!(format!("mxc://example.org/m{n}"))))
        .collect();
    codes.insert("two words".into(), json!("mxc://example.org/a"));
    codes.insert("bad_url".into(), json!("https://example.org/a"));
    codes.insert("bad_type".into(), json!(7));
    codes.insert(
        "\u{202e}as_object".into(),
        json!({ "url": "mxc://example.org/a" }),
    );
    let few: serde_json::Map<String, Value> = codes
        .iter()
        .filter(|(code, _)| !code.starts_with('e') || code.as_str() == "e0000")
        .map(|(code, url)| (code.clone(), url.clone()))
        .collect();
    let pack = parse_pack_json(&json!({ "shortcodes": codes }), "Personal", "user").unwrap();
    assert_tame(&pack);
    assert_eq!(pack.emojis.len(), MAX_IMAGES_PER_PACK);
    assert!(pack.stickers.is_empty());
    let pack = parse_pack_json(&json!({ "shortcodes": few }), "Personal", "user").unwrap();
    let kept: Vec<_> = pack.emojis.iter().map(|e| e.shortcode.as_str()).collect();
    assert_eq!(kept, ["e0000", "as_object"]);
    // It counts only where the other form gives nothing.
    let both = json!({
        "images": { "new": { "url": "mxc://example.org/a" } },
        "shortcodes": few,
    });
    let pack = parse_pack_json(&both, "Personal", "user").unwrap();
    assert_eq!(pack.emojis.len(), 1);
    let unusable = json!({ "images": { "new": { "url": "" } }, "shortcodes": few });
    let pack = parse_pack_json(&unusable, "Personal", "user").unwrap();
    assert_eq!(pack.emojis.len(), 2);
}

#[test]
fn a_reaction_with_a_custom_emoji_names_it_both_ways() {
    let extra = reaction_shortcode("blobcat").unwrap();
    assert_eq!(
        Value::Object(extra),
        json!({
            "shortcode": ":blobcat:",
            "com.beeper.reaction.shortcode": ":blobcat:"
        })
    );
    assert_eq!(
        reaction_shortcode(":blobcat:").unwrap()["shortcode"],
        ":blobcat:"
    );
    assert!(reaction_shortcode("two words").is_none());
    assert!(reaction_shortcode("").is_none());
}

#[test]
fn a_name_as_long_as_matrix_allows_is_kept_and_goes_out_whole() {
    // 100 bytes, however many letters they are.
    for (kept, dropped) in [
        ("x".repeat(100), "x".repeat(101)),
        ("\u{e9}".repeat(50), "\u{e9}".repeat(51)),
    ] {
        let images = json!({
            &kept: { "url": "mxc://example.org/kept" },
            &dropped: { "url": "mxc://example.org/dropped" },
        });
        let pack = the_same_both_ways(&json!({ "images": images })).unwrap();
        let emojis: Vec<_> = pack.emojis.iter().map(|e| e.shortcode.as_str()).collect();
        assert_eq!(emojis, [kept.as_str()]);
        let stickers: Vec<_> = pack.stickers.iter().map(|s| s.shortcode.as_str()).collect();
        assert_eq!(stickers, [kept.as_str()]);
        let extra = reaction_shortcode(&kept).expect("a name of a pack");
        assert_eq!(extra["shortcode"], format!(":{kept}:"));
        assert!(reaction_shortcode(&dropped).is_none());
    }
}

#[test]
fn only_plain_mxc_addresses_are_valid() {
    assert!(is_valid_mxc("mxc://example.org/abc-DEF_123"));
    assert!(is_valid_mxc("mxc://[::1]:8448/abc"));
    for bad in [
        "https://example.org/abc",
        "mxc://example.org/",
        "mxc://example.org/a/b",
        "mxc://exa mple.org/abc",
        "mxc://example.org/a\"onerror=\"x",
        "mxc://example.org/abc?x=1",
        "mxc://",
    ] {
        assert!(!is_valid_mxc(bad), "{bad}");
    }
    assert!(!is_valid_mxc(&format!(
        "mxc://example.org/{}",
        "a".repeat(MAX_MXC_LEN)
    )));
}

#[test]
fn convert_sdk_pack_enforces_limits_usage_and_sanitization() {
    use std::collections::{BTreeMap, BTreeSet};

    use matrix_sdk::ruma::events::room::ImageInfo;
    use matrix_sdk::ruma::events::room::image_pack::{
        ImagePackImage, PackUsage, RoomImagePackEventContent,
    };
    use matrix_sdk::ruma::{OwnedMxcUri, UInt, owned_room_id};

    let make_img = |url: &str| ImagePackImage::new(OwnedMxcUri::from(url));

    // 1. State key > 255 is rejected.
    let mut too_long_key = ImagePack {
        room_id: owned_room_id!("!pack:example.org"),
        state_key: "k".repeat(256),
        content: RoomImagePackEventContent::new(BTreeMap::from([(
            "blob".into(),
            make_img("mxc://example.org/blob"),
        )])),
        is_enabled_globally: false,
    };
    assert!(convert_sdk_pack(&too_long_key).is_none());

    // 2. Unknown-only usage loads as both emoji and sticker; empty images returns None.
    too_long_key.state_key = "valid".into();
    too_long_key.content.pack.usage = BTreeSet::from([PackUsage::from("other_usage")]);
    let unknown_usage = convert_sdk_pack(&too_long_key).expect("unknown usage loads as both");
    assert_eq!(unknown_usage.emojis.len(), 1);
    assert_eq!(unknown_usage.stickers.len(), 1);
    too_long_key.content.pack.usage.clear();
    too_long_key.content.images.clear();
    assert!(convert_sdk_pack(&too_long_key).is_none());

    // 3. Emoticon-only vs Sticker-only vs empty-usage (both), plus display_name fallback.
    let mut emote_only = ImagePack {
        room_id: owned_room_id!("!pack:example.org"),
        state_key: "emotes".into(),
        content: RoomImagePackEventContent::new(BTreeMap::from([(
            "wave".into(),
            make_img("mxc://example.org/wave"),
        )])),
        is_enabled_globally: true,
    };
    emote_only.content.pack.usage = BTreeSet::from([PackUsage::Emoticon]);
    let converted = convert_sdk_pack(&emote_only).expect("emoticon pack");
    assert_eq!(converted.name, "Pack");
    assert_eq!(converted.id, "!pack:example.org|emotes");
    assert_eq!(
        converted.global_target(),
        Some(("!pack:example.org", "emotes"))
    );
    assert!(converted.is_enabled_globally);
    assert_eq!(converted.emojis.len(), 1);
    assert!(converted.stickers.is_empty());

    let mut sticker_only = emote_only.clone();
    sticker_only.content.pack.usage = BTreeSet::from([PackUsage::Sticker]);
    sticker_only.content.pack.display_name = Some("  \u{200b}  ".into());
    let converted = convert_sdk_pack(&sticker_only).expect("sticker pack");
    assert_eq!(converted.name, "Pack");
    assert!(converted.emojis.is_empty());
    assert_eq!(converted.stickers.len(), 1);

    // 4. Cap at MAX_IMAGES_PER_PACK (300) and sanitize/validate hostile entries.
    let mut images = BTreeMap::new();
    for n in 0..(MAX_IMAGES_PER_PACK + 40) {
        images.insert(
            format!("e{n:04}"),
            make_img(&format!("mxc://example.org/m{n}")),
        );
    }
    let long_code = "x".repeat(MAX_SHORTCODE_LEN + 1);
    let long_mxc = format!("mxc://example.org/{}", "a".repeat(MAX_MXC_LEN));
    images.insert(long_code, make_img("mxc://example.org/longcode"));
    images.insert("two words".into(), make_img("mxc://example.org/spaces"));
    images.insert(":col:ons:".into(), make_img("mxc://example.org/colons"));
    images.insert("\u{200b}".into(), make_img("mxc://example.org/blank"));
    images.insert("aaa_badurl".into(), make_img("https://example.org/x.png"));
    images.insert("aaa_longurl".into(), make_img(&long_mxc));

    let mut good_img = make_img("mxc://example.org/ok");
    good_img.body = Some("Line\none\u{1b}[31m".into());
    let mut info = ImageInfo::new();
    info.width = Some(UInt::new(128).unwrap());
    info.height = Some(UInt::new(64).unwrap());
    info.size = Some(UInt::new(4096).unwrap());
    info.mimetype = Some("image/png\"><bad>".into());
    good_img.info = Some(info);
    images.insert("aaa_ok".into(), good_img);

    let mut valid_mime_img = make_img("mxc://example.org/ok2");
    let mut info2 = ImageInfo::new();
    info2.mimetype = Some("image/webp".into());
    valid_mime_img.info = Some(info2);
    images.insert("aaa_ok2".into(), valid_mime_img);

    let mut content = RoomImagePackEventContent::new(images);
    content.pack.display_name = Some(format!("Evil\u{7}{}", "n".repeat(200)));
    let hostile = ImagePack {
        room_id: owned_room_id!("!hostile:example.org"),
        state_key: String::new(),
        content,
        is_enabled_globally: false,
    };
    let pack = convert_sdk_pack(&hostile).expect("converted");
    assert_eq!(pack.emojis.len(), MAX_IMAGES_PER_PACK);
    assert_eq!(pack.stickers.len(), MAX_IMAGES_PER_PACK);
    assert!(pack.name.starts_with("Eviln"), "{}", pack.name);
    assert!(crate::text::width(&pack.name) <= MAX_NAME_WIDTH);
    let ok = pack
        .stickers
        .iter()
        .find(|s| s.shortcode == "aaa_ok")
        .expect("ok sticker kept");
    assert_eq!(ok.name, "Line one[31m");
    assert_eq!(ok.dimensions, Some((128, 64)));
    assert_eq!(ok.size, Some(4096));
    assert_eq!(ok.mime, None);
    let ok2 = pack
        .stickers
        .iter()
        .find(|s| s.shortcode == "aaa_ok2")
        .expect("ok2 sticker kept");
    assert_eq!(ok2.mime.as_deref(), Some("image/webp"));
}

#[test]
fn parse_raw_room_image_pack_rescues_valid_images_when_ruma_fails() {
    use matrix_sdk::ruma::room_id;

    let rid = room_id!("!pack:example.org");
    let raw_event = json!({
        "type": "m.room.image_pack",
        "state_key": "ponies",
        "sender": "@alice:example.org",
        "origin_server_ts": 1_700_000_000_000u64,
        "event_id": "$ev1:example.org",
        "content": {
            "pack": {
                "display_name": "Rescued Pack",
                "usage": ["custom_only"]
            },
            "images": {
                "float_dims": {
                    "url": "mxc://example.org/float",
                    "info": { "w": 128.5, "h": 128 }
                },
                "missing_url": {
                    "body": "broken"
                },
                "good_cat": {
                    "url": "mxc://example.org/good",
                    "body": "Good Cat",
                    "info": { "w": 64, "h": 64, "mimetype": "image/png" }
                }
            }
        }
    });
    let raw_str = raw_event.to_string();

    // Confirm strict Ruma deserialization rejects this event (float w + missing url).
    let raw_ruma: matrix_sdk::ruma::serde::Raw<SyncStateEvent<RoomImagePackEventContent>> =
        matrix_sdk::ruma::serde::Raw::from_json_string(raw_str.clone()).unwrap();
    assert!(raw_ruma.deserialize().is_err());

    // Raw fallback rescues the valid entries and keeps room_id / state_key / global flag.
    let pack = parse_raw_room_image_pack(&raw_str, rid, "Fallback Room", true)
        .expect("raw fallback rescues valid images");
    assert_eq!(pack.name, "Rescued Pack");
    assert_eq!(pack.id, "!pack:example.org|ponies");
    assert_eq!(pack.global_target(), Some(("!pack:example.org", "ponies")));
    assert!(pack.is_enabled_globally);
    assert_eq!(pack.emojis.len(), 2);
    assert_eq!(pack.stickers.len(), 2);
    let good = pack
        .stickers
        .iter()
        .find(|s| s.shortcode == "good_cat")
        .expect("good_cat sticker rescued");
    assert_eq!(good.name, "Good Cat");
    assert_eq!(good.dimensions, Some((64, 64)));
    let float_img = pack
        .stickers
        .iter()
        .find(|s| s.shortcode == "float_dims")
        .expect("float_dims image rescued without dimensions");
    assert_eq!(float_img.dimensions, None);

    // State key > 255 is rejected even by raw fallback.
    let mut bad_key = raw_event;
    bad_key["state_key"] = Value::String("k".repeat(256));
    assert!(parse_raw_room_image_pack(&bad_key.to_string(), rid, "Fallback", false).is_none());
}
