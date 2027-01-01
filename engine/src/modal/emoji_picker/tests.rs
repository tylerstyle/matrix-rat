use emojis::Emoji;

use super::{CUSTOM_CELL, EMOJI_CELL, EmojiPicker, GridRowKind, Pick, QuickReactPopup};
use crate::matrix::{CustomEmoji, EmoteCatalog};
use crate::modal::Modal;

#[test]
fn picker_navigation_stays_in_bounds() {
    let mut picker = EmojiPicker::default();
    picker.step(-1);
    assert_eq!(picker.selected, 0);
    picker.step(-(picker.columns as isize));
    assert_eq!(picker.selected, 0);
    picker.step(picker.columns as isize);
    assert_eq!(picker.selected, picker.columns);
    picker.set_query("rat".into());
    assert_eq!(picker.selected, 0);
    assert!(picker.is_searching());
    assert!(picker.sections().is_empty());
    assert_eq!(
        picker.selected(),
        Some(Pick::Unicode(emojis::get("🐀").unwrap()))
    );
    picker.step(1_000_000);
    assert_eq!(picker.selected, 0);
    picker.set_query("zzzzqqqq".into());
    picker.step(1);
    assert!(picker.selected().is_none());
    picker.scroll_by(5);
    assert_eq!(picker.scroll, 0);
}

#[test]
fn the_picker_offers_custom_emoji_grouped_by_pack_with_section_headers() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "user".into(),
            name: "Blobs".into(),
            room_id: Some("!r:example.org".into()),
            state_key: Some("blobs_key".into()),
            is_enabled_globally: true,
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
        }],
    };
    let mut picker = EmojiPicker::for_reaction(0, "$m".into());
    picker.set_custom(&catalog);
    // Pack section header comes first, then 4 custom emoji, then SMILEYS & EMOTION header.
    let sec0 = &picker.sections()[0];
    assert_eq!(sec0.category, crate::emoji::EmojiCategory::Custom);
    assert_eq!(sec0.title, "BLOBS");
    assert!(sec0.is_custom_pack);
    assert_eq!(sec0.range, 0..4);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", true))
    );
    let custom: Vec<&str> = (0..4)
        .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
        .collect();
    assert_eq!(custom, ["blob", "blobcat", "partyblob", "blobwave"]);
    assert!(matches!(picker.results[4], Pick::Unicode(_)));
    assert_eq!(
        picker.sections()[1].category,
        crate::emoji::EmojiCategory::SmileysAndEmotion
    );
    assert_eq!(picker.sections()[1].title, "SMILEYS & EMOTION");

    // Row 0 = BLOBS header, rows 1-2 = 3 custom + 1 custom, row 3 = SMILEYS header, row 4 = Unicode.
    assert_eq!(picker.cell_of(0), Some((1, 0, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(2), Some((1, 28, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(3), Some((2, 0, CUSTOM_CELL)));
    assert_eq!(picker.cell_of(4), Some((4, 0, EMOJI_CELL)));
    let cells = picker.cells(1..3);
    assert_eq!(cells.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 1, 2, 3]);

    // Down/Up skip section header rows cleanly while keeping the column goal (`2 * 14 = 28`).
    picker.selected = 2;
    picker.step_rows(1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 13);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);

    // Typed: flat fuzzy-ranked search with custom emoji first.
    picker.set_query("blob".into());
    assert!(picker.is_searching());
    assert!(picker.sections().is_empty());
    let found: Vec<&str> = (0..4)
        .map(|at| picker.custom_at(at).unwrap().shortcode.as_str())
        .collect();
    assert_eq!(found, ["blob", "blobcat", "blobwave", "partyblob"]);
    // Clearing search returns cleanly to the continuous sectioned list.
    picker.set_query(String::new());
    assert!(!picker.is_searching());
    assert!(!picker.sections().is_empty());
    // The same packs again change nothing; toggling global updates both targets and headers.
    picker.selected = 2;
    picker.set_global_enabled("!r:example.org", "blobs_key", false);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", false))
    );
    picker.set_custom(&catalog);
    assert_eq!(picker.selected, 2);
    // Debug never leaks IDs, pack names, shortcodes, queries, or skin tone variants.
    picker.set_skin_tone(crate::emoji::SkinTone::MediumDark);
    picker.set_query("partyb".into());
    let debug = format!("{picker:?} {:?}", Modal::Emoji(picker.clone()));
    for secret in [
        "example.org",
        "blob",
        "Blobs",
        "blobs_key",
        "$m",
        "partyb",
        "MediumDark",
    ] {
        assert!(!debug.contains(secret), "{secret} leaked in {debug}");
    }
    assert!(debug.contains("skin_tone_set: true"), "{debug}");
    picker.set_custom(&EmoteCatalog::default());
    assert!(picker.custom.is_empty());
    assert!(picker.results.iter().all(|p| matches!(p, Pick::Unicode(_))));
}

#[test]
fn packs_arriving_while_the_picker_is_open_leave_the_selection_on_its_emoji() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let pack = |id: &str, name: &str, codes: &[&str]| crate::matrix::EmotePack {
        id: id.into(),
        name: name.into(),
        emojis: codes
            .iter()
            .map(|code| CustomEmoji {
                pack_name: name.into(),
                ..emoji(code)
            })
            .collect(),
        stickers: Vec::new(),
        ..crate::matrix::EmotePack::default()
    };
    let mut picker = EmojiPicker::default();
    picker.step_rows(5);
    picker.step(3);
    picker.scroll = 4;
    let before = picker.selected();
    let top_before = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    picker.set_custom(&EmoteCatalog {
        packs: vec![pack(
            "p1",
            "Blobs",
            &["blob", "blobcat", "partyblob", "blobwave"],
        )],
    });
    assert_eq!(picker.selected(), before);
    // Blobs inserts 3 rows above SMILEYS (header + 3 custom + 1 custom), so scroll
    // shifts from 4 to 7 to keep the exact same top visible emoji row.
    assert_eq!(picker.scroll, 7);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // A custom emoji stays selected as another pack comes in before it.
    // Simulate a frame having drawn (clearing the pending `reveal` from `step_rows(5)`),
    // then move selection off-screen while scrolled at row 7.
    picker.reveal = false;
    picker.selected = 1;
    let blobcat = picker.custom_at(1).unwrap().clone();
    picker.set_custom(&EmoteCatalog {
        packs: vec![
            pack("p0", "Rats", &["ratwave", "ratparty"]),
            pack("p1", "Blobs", &["blob", "blobcat", "partyblob", "blobwave"]),
        ],
    });
    assert_eq!(picker.custom_at(picker.selected), Some(&blobcat));
    // Rats inserts 2 rows (header + 2 custom) above Blobs and SMILEYS.
    assert_eq!(picker.scroll, 9);
    assert!(!picker.reveal);
    // One that is gone leaves the selection where it was.
    picker.set_custom(&EmoteCatalog {
        packs: vec![pack("p0", "Rats", &["ratwave", "ratparty", "blob"])],
    });
    assert_eq!(picker.selected, 3);
}

#[test]
fn set_custom_preserves_section_scroll_reveal_and_target_headers() {
    use crate::emoji::{EmojiCategory, RecentEntry};
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "p1".into(),
            name: "Blobs".into(),
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
            ..crate::matrix::EmotePack::default()
        }],
    };

    // 1. Selecting a recent emoji inside PEOPLE & BODY keeps selection, tab, and
    //    scroll inside PEOPLE & BODY (never jumping back to RECENT) when packs arrive.
    let mut picker = EmojiPicker::open(
        None,
        &[RecentEntry::Unicode {
            emoji: "👋".into()
        }],
        &EmoteCatalog::default(),
        crate::emoji::SkinTone::Default,
    );
    let people_sec = picker
        .sections()
        .iter()
        .position(|s| s.category == EmojiCategory::PeopleAndBody)
        .unwrap();
    let wave = emojis::get("👋").unwrap();
    let wave_in_people = picker.sections()[people_sec]
        .range
        .clone()
        .find(|&idx| picker.results[idx] == Pick::Unicode(wave))
        .expect("👋 in PEOPLE & BODY");
    picker.set_category(EmojiCategory::PeopleAndBody);
    picker.selected = wave_in_people;
    picker.reveal = true;
    let layout_before = picker.grid_layout();
    let wave_row = layout_before
        .iter()
        .position(|row| match row.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&wave_in_people),
            GridRowKind::Header(_) => false,
        })
        .unwrap();
    picker.scroll = wave_row;
    let top_before = match layout_before[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };

    picker.set_custom(&catalog);
    assert_eq!(picker.selected(), Some(Pick::Unicode(wave)));
    assert!(!picker.is_recent(picker.selected));
    assert_eq!(
        picker.section_of_result(picker.selected).unwrap().category,
        EmojiCategory::PeopleAndBody
    );
    assert_eq!(picker.category, EmojiCategory::PeopleAndBody);
    assert_eq!(picker.scroll, wave_row + 3);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // 2. After wheel-scrolling away while selection stays at index 0, arriving packs
    //    do NOT set `reveal = true` or snap back to row 0.
    let mut picker = EmojiPicker::default();
    assert_eq!(picker.selected, 0);
    picker.scroll_by(6);
    assert!(!picker.reveal);
    let old_scroll = picker.scroll;
    let top_before = match picker.grid_layout()[old_scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    picker.set_custom(&catalog);
    assert!(!picker.reveal, "wheel-scrolled view must not snap back");
    assert_eq!(picker.scroll, old_scroll + 3);
    let top_after = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected item row"),
    };
    assert_eq!(top_after, top_before);

    // 2b. Arrow key (setting `reveal = true` while selection is off-screen) + arriving
    //     pack in the same frame preserves `reveal == true` and syncs category from
    //     selection instead of scroll.
    let mut picker = EmojiPicker::default();
    let initial_cat = picker.category;
    picker.scroll_by(40);
    assert_ne!(picker.category, initial_cat);
    // Simulate arrow key marking reveal pending while selection stays at index 0.
    picker.reveal = true;
    picker.set_custom(&catalog);
    assert!(
        picker.reveal,
        "pending reveal from arrow key must survive arriving packs"
    );
    assert_eq!(
        picker.category, initial_cat,
        "category must sync from selection when reveal is pending"
    );

    // 3. When CUSTOM rows are inserted above SMILEYS, scroll advances by the exact
    //    height of the inserted rows so the same top emoji stays at row 0 of viewport.
    let mut picker = EmojiPicker::default();
    picker.scroll_by(3);
    let old_scroll = picker.scroll;
    let smiley_top = match picker.grid_layout()[old_scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
    };
    picker.set_custom(&catalog);
    assert_eq!(picker.scroll, old_scroll + 3);
    let new_top = match picker.grid_layout()[picker.scroll].kind {
        GridRowKind::Items { start, .. } => picker.results[start],
        GridRowKind::Header(_) => panic!("expected SMILEYS item row"),
    };
    assert_eq!(new_top, smiley_top);

    // 4. When custom emojis are identical except a legacy pack becomes a stable
    //    `m.room.image_pack`, headers refresh so `[○ all rooms]` appears; flipping
    //    only `is_enabled_globally` updates in place without refiltering.
    let mut picker = EmojiPicker::open(None, &[], &catalog, crate::emoji::SkinTone::Default);
    assert_eq!(picker.section_global_target(0), None);
    let stable = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "p1".into(),
            name: "Blobs".into(),
            room_id: Some("!r:example.org".into()),
            state_key: Some("blobs_key".into()),
            is_enabled_globally: false,
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
        }],
    };
    let count_before = picker.refilter_count();
    picker.set_custom(&stable);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", false))
    );
    assert_eq!(picker.refilter_count(), count_before + 1);

    let mut enabled = stable.clone();
    enabled.packs[0].is_enabled_globally = true;
    picker.set_custom(&enabled);
    assert_eq!(
        picker.section_global_target(0),
        Some(("!r:example.org", "blobs_key", true))
    );
    assert_eq!(picker.refilter_count(), count_before + 1);
}

#[test]
fn up_and_down_keep_their_column_across_short_and_wide_rows_and_pages_stop_at_the_ends() {
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Blobs".into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "user".into(),
            name: "Blobs".into(),
            emojis: ["blob", "blobcat", "partyblob", "blobwave"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
            ..crate::matrix::EmotePack::default()
        }],
    };
    let mut picker = EmojiPicker::for_reaction(0, "$m".into());
    picker.set_custom(&catalog);
    let row_of = |picker: &EmojiPicker| picker.cell_of(picker.selected).unwrap().0;

    // From column 2 of the first custom row down through the 1-item row into Unicode.
    picker.selected = 2;
    picker.step_rows(1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    // Column x = 2 * CUSTOM_CELL = 28 -> Unicode cell at index 9 (x = 27..30).
    assert_eq!(picker.selected, 4 + 9);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 2);

    // From narrow cell into wide cell and back keeps column goal.
    picker.selected = 4 + 2;
    picker.goal = None;
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 4 + 2);

    // After sideways step, goal resets.
    picker.step(1);
    picker.step_rows(-1);
    assert_eq!(picker.selected, 3);
    picker.step_rows(1);
    assert_eq!(picker.selected, 4 + 3);

    // Clamping at first and last item rows.
    picker.step_rows(-1_000);
    assert_eq!(picker.selected, 0);
    picker.step_rows(1_000);
    assert_eq!(row_of(&picker), picker.grid_rows() - 1);
}

#[test]
fn continuous_sections_scroll_spy_skin_tone_and_pack_subsections() {
    use crate::emoji::{EmojiCategory, RecentEntry, SkinTone};

    let recent = vec![
        RecentEntry::Unicode {
            emoji: "👍".to_owned(),
        },
        RecentEntry::Unicode {
            // Same base emoji with a different tone deduplicates under active SkinTone.
            emoji: "👍🏽".to_owned(),
        },
        RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "partyblob".to_owned(),
            url: "mxc://example.org/partyblob".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "gone".to_owned(),
            url: "mxc://example.org/gone".to_owned(),
        },
    ];
    let custom_emoji = |code: &str, pack: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: pack.into(),
    };
    let catalog = EmoteCatalog {
        packs: vec![
            crate::matrix::EmotePack {
                id: "p1".into(),
                name: "Blobs".into(),
                room_id: Some("!r1:example.org".into()),
                state_key: Some("k1".into()),
                is_enabled_globally: true,
                emojis: vec![
                    custom_emoji("blob", "Blobs"),
                    custom_emoji("partyblob", "Blobs"),
                ],
                stickers: Vec::new(),
            },
            crate::matrix::EmotePack {
                id: "p2".into(),
                name: "Cats".into(),
                emojis: vec![custom_emoji("catjam", "Cats")],
                stickers: Vec::new(),
                ..crate::matrix::EmotePack::default()
            },
        ],
    };

    // Without custom or recent, tabs are only the 9 Unicode groups (no "All").
    let mut plain = EmojiPicker::default();
    assert_eq!(plain.categories(), &EmojiCategory::UNICODE);
    assert!(!plain.categories().contains(&EmojiCategory::Recent));
    assert!(!plain.categories().contains(&EmojiCategory::Custom));
    plain.set_category(EmojiCategory::Flags);
    plain.step_category(1);
    assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);
    plain.set_category(EmojiCategory::Custom);
    assert_eq!(plain.category, EmojiCategory::SmileysAndEmotion);

    // With recent + 2 custom packs + Medium skin tone:
    let mut picker = EmojiPicker::open(None, &recent, &catalog, SkinTone::Medium);
    assert_eq!(picker.categories()[0], EmojiCategory::Recent);
    assert_eq!(picker.categories()[1], EmojiCategory::Custom);
    // 👍 and 👍🏽 collapse into one 👍🏽 in RECENT, followed by 🚀 and :partyblob:.
    assert_eq!(picker.recent_len(), 3);
    assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏽").unwrap()));
    assert_eq!(picker.results[1], Pick::Unicode(emojis::get("🚀").unwrap()));
    assert_eq!(picker.custom_at(2).unwrap().shortcode, "partyblob");
    assert!(picker.is_recent(2));
    // Custom packs appear as separate subsections in catalog order.
    assert_eq!(picker.sections()[0].title, "RECENT");
    assert_eq!(picker.sections()[1].title, "BLOBS");
    assert!(picker.sections()[1].pack_target.is_some());
    assert_eq!(picker.sections()[2].title, "CATS");
    assert!(picker.sections()[2].pack_target.is_none());
    // Recent items still appear in their standard category sections below.
    let partyblob_count = (0..picker.results.len())
        .filter(|&i| {
            picker
                .custom_at(i)
                .is_some_and(|c| c.shortcode == "partyblob")
        })
        .count();
    assert_eq!(partyblob_count, 2);
    let thumbs_count = picker
        .results
        .iter()
        .filter(|&&p| p == Pick::Unicode(emojis::get("👍🏽").unwrap()))
        .count();
    assert_eq!(thumbs_count, 2);

    // Tab jump selects the section's first item and scrolls its header to the top;
    // clearing a search restores continuous sections.
    picker.set_query("cat".into());
    assert!(picker.is_searching());
    picker.set_category(EmojiCategory::AnimalsAndNature);
    assert!(!picker.is_searching());
    assert_eq!(picker.category, EmojiCategory::AnimalsAndNature);
    assert!(matches!(
        picker.selected(),
        Some(Pick::Unicode(e)) if e.group() == emojis::Group::AnimalsAndNature
    ));
    // Scrolling down updates active tab via scroll-spy.
    picker.scroll_by(40);
    assert_ne!(picker.category, EmojiCategory::Recent);
    // Switching skin tone live updates Unicode results everywhere.
    picker.set_skin_tone(SkinTone::Dark);
    assert_eq!(picker.results[0], Pick::Unicode(emojis::get("👍🏿").unwrap()));
    // If custom packs disappear, Custom tab vanishes cleanly.
    picker.set_custom(&EmoteCatalog::default());
    assert!(!picker.categories().contains(&EmojiCategory::Custom));
}

#[test]
fn emoji_picker_open_populates_once_for_compose_and_reaction() {
    use crate::emoji::RecentEntry;
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};

    let catalog = EmoteCatalog {
        packs: vec![EmotePack {
            id: "p".into(),
            name: "Pack".into(),
            emojis: vec![CustomEmoji {
                shortcode: "blobcat".into(),
                url: "mxc://example.org/blobcat".into(),
                body: None,
                pack_name: "Pack".into(),
            }],
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    let recent = vec![
        RecentEntry::Unicode {
            emoji: "🚀".to_owned(),
        },
        RecentEntry::Custom {
            shortcode: "blobcat".to_owned(),
            url: "mxc://example.org/blobcat".to_owned(),
        },
    ];

    let react = EmojiPicker::open(
        Some((0, "$ev".into())),
        &recent,
        &catalog,
        crate::emoji::SkinTone::Default,
    );
    assert_eq!(react.refilter_count(), 1);
    assert_eq!(react.recent_len(), 2);
    assert_eq!(react.custom.len(), 1);
    assert_eq!(react.selected, 0);

    let compose = EmojiPicker::open(None, &recent, &catalog, crate::emoji::SkinTone::Default);
    assert_eq!(compose.refilter_count(), 1);
    assert_eq!(compose.recent_len(), 2);
    assert_eq!(compose.custom.len(), 1);
    assert_eq!(compose.selected, 0);
    assert_eq!(
        compose.results[0],
        Pick::Unicode(emojis::get("🚀").unwrap())
    );
    assert_eq!(compose.results[1], Pick::Custom(0));
}

#[test]
fn quick_react_popup_steps_wraps_and_redacts_debug() {
    let mut qr = QuickReactPopup::new(
        crate::menu::MessageRef {
            room_id: "!secret-room:example.org".into(),
            thread: None,
            id: "$secret-msg:example.org".into(),
            ids_of: 0,
            item: Some(crate::model::ItemRef::Event(
                "$secret-msg:example.org".into(),
            )),
            index: 0,
            state: crate::model::SendState::Sent,
            kind: crate::model::MsgKind::Text,
            on_server: true,
            pinned: false,
        },
        crate::emoji::resolve_quick_reactions(None, crate::emoji::SkinTone::Default),
        crate::menu::Anchor::at(4, 4),
    );
    assert_eq!(qr.more_index(), 7);
    assert_eq!(qr.selected_emoji().map(Emoji::as_str), Some("👍"));
    qr.step(-1);
    assert_eq!(qr.selected, 7);
    assert!(qr.selected_emoji().is_none());
    qr.step(1);
    assert_eq!(qr.selected, 0);
    let dbg = format!("{qr:?}");
    for secret in ["!secret-room", "$secret-msg", "👍", "❤️"] {
        assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
    }
}
