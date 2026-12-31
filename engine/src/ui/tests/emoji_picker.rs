//! The window that emoji are picked from, for a message and for a reaction: its sizes, its
//! categories, the recent and the custom ones, the skin tone, and what Enter and a click do in it.

use super::*;

#[test]
fn emoji_picker() {
    let mut app = App::demo();
    render(&mut app, 100, 30);
    app.perform(Action::OpenEmoji);
    for c in "cat".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn emoji_picker_custom() {
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
    let mut app = App::demo();
    let emoji = |code: &str| CustomEmoji {
        shortcode: code.into(),
        url: format!("mxc://example.org/{code}"),
        body: None,
        pack_name: "Rat pack".into(),
    };
    app.emotes.catalog = EmoteCatalog {
        packs: vec![EmotePack {
            id: "user".into(),
            name: "Rat pack".into(),
            emojis: ["ratwave", "ratparty", "blobrat", "a_very_long_rat_name"]
                .map(emoji)
                .to_vec(),
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    // On an 80x24 terminal, reacting to a message via the full picker: custom pack
    // header, then custom emoji by name, then Unicode sections.
    render(&mut app, 80, 24);
    app.timeline.selected = Some(1);
    app.perform(Action::React);
    app.on_event(key(KeyCode::Char('+')));
    // Drawn once, so that the arrows know the grid: down to the second row of
    // custom emoji.
    render(&mut app, 80, 24);
    app.on_event(key(KeyCode::Down));
    insta::assert_snapshot!(render(&mut app, 80, 24));
}

#[test]
fn the_emoji_picker_stays_on_screen_when_the_composer_is_not_drawn() {
    use crate::modal::{EmojiPicker, Modal};
    use crate::ui::hit::HitId;

    // Drawn above the composer of a large window.
    let mut app = App::demo();
    app.modal = Some(Modal::Emoji(EmojiPicker::default()));
    render(&mut app, 120, 40);
    assert!(app.composer_view.area.y > 30);

    // The window shrinks to one pane, and that is the room list: there is no
    // composer to sit by, and where it was is far below the window now.
    app.focus = Pane::Sidebar;
    render(&mut app, 50, 14);
    let picker = app
        .hits
        .rect_of(HitId::Overlay)
        .expect("the picker is drawn");
    assert_eq!(picker.intersection(app.screen), picker, "{picker:?}");
    // Nor is anything else placed by it.
    assert!(app.composer_view.area.is_empty());
    assert!(app.composer_view.cursor.is_none());
}

#[test]
fn emoji_picker_responsive_recent_categories_and_touch_snapshots() {
    use super::hit::HitId;
    use crate::action::Action;
    use crate::emoji::EmojiCategory;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::modal::Modal;
    use crate::platform::Platform;
    use crate::storage::{Key, MemStorage, Storage};

    let storage = MemStorage::default();
    let make_app = |storage: &MemStorage, platform: Platform, touch: bool, seed: bool| {
        let mut app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(storage.clone()),
            Box::new(crate::probes::NothingHere),
            None,
            crate::theme::ColorScheme::Dark,
        );
        app.set_platform(platform);
        app.set_saved_stored(true);
        app.user_id = Some("@alice:example.org".into());
        app.recent_emoji = crate::emoji::RecentEmoji::for_owner("@alice:example.org");
        app.coarse_pointer = touch;
        if touch {
            app.set_key_bar(true);
        }
        if seed {
            app.recent_emoji.record_unicode("🐙");
            app.recent_emoji.record_unicode("🥳");
            app.recent_emoji.record_unicode("🚀");
        }
        app
    };

    // 1. Reaction flow across 80x24, 120x40, 200x60: `r` opens standalone Quick-React
    //    Pill; `+` morphs into the Option A sectioned picker.
    let mut react_app = make_app(&storage, Platform::Terminal, false, true);
    react_app.perform(Action::Focus(Pane::Timeline));
    react_app.timeline.selected = Some(0);
    react_app.perform(Action::React);
    assert!(matches!(react_app.modal, Some(Modal::QuickReact(_))));
    let qr80 = render(&mut react_app, 80, 24);
    assert!(qr80.contains("╭") && qr80.contains("│ + │"), "{qr80}");
    react_app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('+'),
        KeyModifiers::NONE,
    )));
    assert!(matches!(react_app.modal, Some(Modal::Emoji(_))));
    let s80 = render(&mut react_app, 80, 24);
    assert!(s80.contains("Esc close"), "hint line kept at 80x24:\n{s80}");
    insta::assert_snapshot!("emoji_picker_react_80x24", s80);
    let s120 = render(&mut react_app, 120, 40);
    insta::assert_snapshot!("emoji_picker_react_120x40", s120);
    let s200 = render(&mut react_app, 200, 60);
    insta::assert_snapshot!("emoji_picker_react_200x60", s200);

    // Verify Alt-Right / click jumps to sections in reaction flow.
    react_app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::ALT,
    )));
    assert!(matches!(
        &react_app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
    ));
    let _ = render(&mut react_app, 80, 24);
    let animals_idx = EmojiCategory::ALL
        .iter()
        .position(|c| *c == EmojiCategory::AnimalsAndNature)
        .unwrap();
    let tab = react_app
        .hits
        .rect_of(HitId::EmojiCategory(animals_idx))
        .expect("Animals category tab hit rect");
    react_app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tab.x,
        row: tab.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(matches!(
        &react_app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::AnimalsAndNature
    ));

    // 2. Composer flow at 80x24 (RECENT section first, category bar, Enter inserts).
    let mut comp_app = make_app(&storage, Platform::Terminal, false, true);
    comp_app.perform(Action::OpenEmoji);
    assert!(matches!(
        &comp_app.modal,
        Some(Modal::Emoji(p)) if p.react_to.is_none() && p.recent_len() == 3
    ));
    let comp80 = render(&mut comp_app, 80, 24);
    insta::assert_snapshot!("emoji_picker_composer_80x24", comp80);

    // 3. Phone touch grid (41x23): larger 5x2 touch cells AND 2-row category tabs for
    //    both reaction and composer flows (TUI surface; browser uses native HTML overlay).
    let mut phone_react = make_app(&storage, Platform::Terminal, true, true);
    phone_react.perform(Action::Focus(Pane::Timeline));
    phone_react.timeline.selected = Some(0);
    phone_react.perform(Action::React);
    phone_react.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('+'),
        KeyModifiers::NONE,
    )));
    let p_react = render(&mut phone_react, 41, 23);
    let cell0 = phone_react
        .hits
        .rect_of(HitId::Emoji(0))
        .expect("emoji cell 0 hit rect on phone");
    assert_eq!(cell0.width, crate::modal::EMOJI_CELL_TOUCH);
    assert_eq!(cell0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
    let cat0 = phone_react
        .hits
        .rect_of(HitId::EmojiCategory(0))
        .expect("category 0 tab hit rect on phone");
    assert!(cat0.width >= 3, "touch category tab width {}", cat0.width);
    assert_eq!(cat0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
    insta::assert_snapshot!("emoji_picker_react_phone", p_react);

    let mut phone_comp = make_app(&storage, Platform::Terminal, true, true);
    phone_comp.perform(Action::OpenEmoji);
    let p_comp = render(&mut phone_comp, 41, 23);
    let c_cell0 = phone_comp
        .hits
        .rect_of(HitId::Emoji(0))
        .expect("composer emoji cell 0 hit rect on phone");
    assert_eq!(c_cell0.width, crate::modal::EMOJI_CELL_TOUCH);
    assert_eq!(c_cell0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
    insta::assert_snapshot!("emoji_picker_composer_phone", p_comp);

    // 4. Narrow viewport (24x20): without Recent/Custom, all 9 Unicode tabs fit cleanly
    //    with zero overflow; with Recent seeded (10 tabs > 18 cols), bar scrolls to Flags.
    let mut narrow = make_app(&storage, Platform::Terminal, false, false);
    narrow.perform(Action::OpenEmoji);
    if let Some(Modal::Emoji(p)) = &mut narrow.modal {
        p.set_category(EmojiCategory::Flags);
    }
    let s24 = render(&mut narrow, 24, 20);
    let flags_idx = EmojiCategory::ALL
        .iter()
        .position(|c| *c == EmojiCategory::Flags)
        .unwrap();
    assert!(
        narrow
            .hits
            .rect_of(HitId::EmojiCategory(flags_idx))
            .is_some(),
        "Flags tab must remain visible at 24x20:\n{s24}"
    );
    assert!(
        !s24.contains('‹') && s24.contains('🏁'),
        "all 9 Unicode tabs fit cleanly at 24x20:\n{s24}"
    );
    insta::assert_snapshot!("emoji_picker_narrow_flags", s24);

    let mut narrow_overflow = make_app(&storage, Platform::Terminal, false, true);
    narrow_overflow.perform(Action::OpenEmoji);
    if let Some(Modal::Emoji(p)) = &mut narrow_overflow.modal {
        p.set_category(EmojiCategory::Flags);
    }
    let s24_overflow = render(&mut narrow_overflow, 24, 20);
    assert!(
        narrow_overflow
            .hits
            .rect_of(HitId::EmojiCategory(flags_idx))
            .is_some()
            && s24_overflow.contains('‹')
            && s24_overflow.contains('🏁'),
        "overflow bar must scroll Flags into view:\n{s24_overflow}"
    );

    // 5. Starting from empty storage, pressing Enter persists the picked emoji at the
    //    front of Key::RecentEmoji for the logged-in owner.
    let fresh_storage = MemStorage::default();
    assert!(!fresh_storage.exists(&Key::RecentEmoji));
    let mut fresh_app = make_app(&fresh_storage, Platform::Browser, true, false);
    fresh_app.perform(Action::OpenEmoji);
    let _ = render(&mut fresh_app, 41, 23);
    fresh_app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(fresh_storage.exists(&Key::RecentEmoji));
    let reloaded = crate::emoji::RecentEmoji::load(&fresh_storage, "@alice:example.org");
    assert_eq!(
        reloaded.entries().first(),
        Some(&crate::emoji::RecentEntry::Unicode {
            emoji: "😀".to_owned(),
        })
    );
    assert!(fresh_app.composer.text().contains('😀'));
}

#[test]
fn emoji_popup_size_and_category_bar_table_tests() {
    use crate::emoji::EmojiCategory;
    use ratatui::layout::Rect;

    let cases = [
        ((80, 24), false, Some((48, 15))),
        ((60, 20), false, Some((48, 15))),
        ((120, 40), false, Some((55, 16))),
        ((200, 60), false, Some((55, 16))),
        ((100, 8), false, Some((55, 7))),
        ((20, 6), false, Some((18, 5))),
        ((13, 24), false, None),
        ((80, 3), false, None),
        ((10, 3), false, None),
        ((41, 23), true, Some((39, 22))),
        ((36, 24), true, Some((34, 23))),
        ((100, 8), true, Some((72, 7))),
        ((20, 6), true, Some((18, 5))),
        ((13, 20), true, None),
        ((41, 3), true, None),
    ];
    for ((w, h), touch, expected) in cases {
        assert_eq!(
            super::emoji::emoji_popup_size(Rect::new(0, 0, w, h), touch),
            expected,
            "size {w}x{h} touch={touch}"
        );
        let mut app = App::demo();
        app.coarse_pointer = touch;
        app.perform(crate::action::Action::OpenEmoji);
        let _ = render(&mut app, w, h);
    }

    // Category bar layout always keeps the active tab visible and within `0..width`.
    let cats = &EmojiCategory::UNICODE;
    for (width, touch) in [
        (44u16, false),
        (22, false),
        (16, false),
        (35, true),
        (20, true),
    ] {
        for &active in cats {
            let (left, right, pills) =
                super::emoji::category_bar_layout(cats, active, width, touch);
            assert!(
                pills.iter().any(|(c, _, _)| *c == active),
                "active {active:?} missing at width={width} touch={touch}"
            );
            for &(_, x, w) in &pills {
                assert!(
                    x + w <= width.saturating_sub(u16::from(right)),
                    "pill {x}+{w} overflows width={width} right={right}"
                );
                if left {
                    assert!(x >= 1, "left indicator overwritten at width={width}");
                }
            }
        }
    }
}

#[test]
fn emoji_picker_big_screen_cap_and_category_labels() {
    use crate::emoji::EmojiCategory;
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
    use crate::modal::{EMOJI_CELL, Modal};
    use crate::platform::Platform;
    use ratatui::layout::Rect;

    // Browser uses the native HTML `#emoji-overlay`; the 55x16 TUI cap applies to Terminal.
    for platform in [Platform::Terminal] {
        for (w, h) in [(210u16, 60u16), (151, 42)] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.recent_emoji.record_unicode("🚀");
            app.emotes.catalog = EmoteCatalog {
                packs: vec![EmotePack {
                    id: "p".into(),
                    name: "Pack".into(),
                    emojis: vec![CustomEmoji {
                        shortcode: "rat".into(),
                        url: "mxc://example.org/rat".into(),
                        body: None,
                        pack_name: "Pack".into(),
                    }],
                    stickers: Vec::new(),
                    ..EmotePack::default()
                }],
            };
            app.perform(Action::OpenEmoji);
            let _ = render(&mut app, w, h);
            let Some(Modal::Emoji(picker)) = &app.modal else {
                panic!("expected emoji picker");
            };
            assert_eq!(picker.emoji_cell, EMOJI_CELL, "desktop spacing kept");
            // At 55×16 desktop cap: inner.width=51 (17 cols), inner.height=14 minus
            // search, tabs, hairline rule, footer = 10 grid rows (170 cells max).
            let per_page = picker.columns * picker.rows;
            assert!(
                (140..=200).contains(&per_page),
                "expected 140..=200 emoji per page at {w}x{h} on {platform:?}, got {per_page} ({}x{})",
                picker.columns,
                picker.rows
            );
            // All 11 category tabs (Recent, Custom, 9 Unicode groups) plus every active
            // category label (including the longest "Smileys & Emotion") must fit.
            let (outer_w, _) =
                super::emoji::emoji_popup_size(Rect::new(0, 0, w, h), false).unwrap();
            let inner_w = outer_w - 4;
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            for &cat in &EmojiCategory::ALL {
                let (left, right, pills) =
                    super::emoji::category_bar_layout(&EmojiCategory::ALL, cat, inner_w, false);
                assert!(
                    !left && !right && pills.len() == EmojiCategory::ALL.len(),
                    "category bar overflowed at inner_w={inner_w} for {cat:?}: left={left} right={right} pills={}",
                    pills.len()
                );
                if let Some(Modal::Emoji(p)) = &mut app.modal {
                    p.set_category(cat);
                }
                term.draw(|f| super::draw(f, &mut app)).unwrap();
                let overlay = app
                    .hits
                    .rect_of(super::hit::HitId::Overlay)
                    .expect("emoji popup overlay rect");
                let cat_y = app
                    .hits
                    .rect_of(super::hit::HitId::EmojiCategory(1))
                    .expect("category 1 (Custom) tab rect")
                    .y;
                let cat_right = overlay.right() - 2;
                let label = cat.label();
                let label_w = crate::text::width(label) as u16;
                let label_x = cat_right - label_w;
                let buf = term.backend().buffer();
                let drawn: String = (label_x..cat_right)
                    .map(|x| buf[(x, cat_y)].symbol())
                    .collect();
                assert_eq!(
                    drawn, label,
                    "category label at right end of category bar ({label_x}..{cat_right}, y={cat_y}) at {w}x{h} on {platform:?}"
                );
            }
        }
    }

    // 80x24 desktop and 41x23 phone touch keep their compact sizes unchanged.
    assert_eq!(
        super::emoji::emoji_popup_size(Rect::new(0, 0, 80, 24), false),
        Some((48, 15))
    );
    assert_eq!(
        super::emoji::emoji_popup_size(Rect::new(0, 0, 41, 23), true),
        Some((39, 22))
    );
}

#[test]
fn compose_shift_enter_and_shift_click_keep_picker_open_and_react_always_closes() {
    use super::hit::HitId;
    use crate::action::Action;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::modal::Modal;

    let mut app = App::demo();
    app.perform(Action::OpenEmoji);
    let _ = render(&mut app, 80, 24);
    // Shift+Enter inserts and stays open.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::SHIFT,
    )));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    assert_eq!(app.composer.text(), "😀");
    // Shift+click inserts a second emoji and stays open.
    let cell1 = app.hits.rect_of(HitId::Emoji(1)).unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: cell1.x,
        row: cell1.y,
        modifiers: KeyModifiers::SHIFT,
    }));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    assert_eq!(app.composer.text(), "😀😃");
    // Plain Enter inserts the emoji that has the mark, the clicked one, and closes.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "😀😃😃");
    assert_eq!(app.recent_emoji.entries().len(), 2);

    // React mode ignores Shift+Enter and always closes.
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.perform(Action::React);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('+'),
        KeyModifiers::NONE,
    )));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::SHIFT,
    )));
    assert!(app.modal.is_none());
}

#[test]
fn settings_skin_tone_shows_live_preview_and_updates_quick_react_and_picker() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::emoji::SkinTone;
    use crate::modal::{Modal, Setting};

    let dir = std::env::temp_dir().join(format!("matrix-rat-ui-skintone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    std::fs::write(&file, "# skin tone test\n").unwrap();

    let mut app = App::new(&Config::load(&file).unwrap(), file.clone(), None);
    app.set_config_file(&file);
    app.set_platform(crate::platform::Platform::Terminal);
    assert_eq!(app.skin_tone, SkinTone::Default);
    assert_eq!(app.setting_value(Setting::SkinTone), "👋 Default");
    app.perform(Action::Setting(Setting::SkinTone));
    assert_eq!(app.skin_tone, SkinTone::Light);
    assert_eq!(app.setting_value(Setting::SkinTone), "👋🏻 Light");
    assert_eq!(app.quick_reactions()[0].as_str(), "👍🏻");
    assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Light);
    app.perform(Action::OpenEmoji);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.skin_tone() == SkinTone::Light
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kitty_custom_emoji_tiles_show_two_letter_shortcode_fallback_and_full_footer() {
    use crate::action::Action;
    use crate::images::{ImageStore, testing::kitty};
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};

    let mut app = App::demo();
    app.images = ImageStore::new(kitty());
    app.emotes.catalog = EmoteCatalog {
        packs: vec![EmotePack {
            id: "p1".into(),
            name: "Blobs".into(),
            emojis: vec![
                CustomEmoji {
                    shortcode: "blob".into(),
                    url: "mxc://example.org/blob".into(),
                    body: None,
                    pack_name: "Blobs".into(),
                },
                CustomEmoji {
                    shortcode: "ratwave".into(),
                    url: "mxc://example.org/ratwave".into(),
                    body: None,
                    pack_name: "Blobs".into(),
                },
            ],
            stickers: Vec::new(),
            ..EmotePack::default()
        }],
    };
    app.perform(Action::OpenEmoji);
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| super::draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let cell_text = |idx: usize| -> String {
        let r = app.hits.rect_of(super::hit::HitId::Emoji(idx)).unwrap();
        (r.x..r.right())
            .map(|x| buf[(x, r.y)].symbol())
            .collect::<String>()
    };
    assert_eq!(cell_text(0), "bl ");
    assert_eq!(cell_text(1), "ra ");
    let screen = render(&mut app, 80, 24);
    assert!(
        !screen.contains('▫'),
        "non-empty shortcodes should not render bare '▫':\n{screen}"
    );
    assert!(
        screen.contains(":blob:  Blobs"),
        "expected full shortcode and pack name in footer:\n{screen}"
    );
}

#[test]
fn the_longest_names_of_custom_emoji_are_cut_at_the_edge_of_a_narrow_window() {
    use crate::action::Action;
    use crate::images::{ImageStore, testing::kitty};
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack, MAX_SHORTCODE_LEN};

    let long = "wide_rat_".repeat(12)[..MAX_SHORTCODE_LEN].to_owned();
    let open = |pictures: bool| {
        let mut app = App::demo();
        if pictures {
            app.images = ImageStore::new(kitty());
        }
        app.emotes.catalog = EmoteCatalog {
            packs: vec![EmotePack {
                id: "p1".into(),
                name: "Rats".into(),
                emojis: vec![CustomEmoji {
                    shortcode: long.clone(),
                    url: "mxc://example.org/rat".into(),
                    body: None,
                    pack_name: "Rats".into(),
                }],
                stickers: Vec::new(),
                ..EmotePack::default()
            }],
        };
        app
    };
    // The window `app` has open, whole: nothing of it is drawn over its borders.
    let window = |app: &mut App| {
        let mut term = Terminal::new(TestBackend::new(40, 24)).unwrap();
        term.draw(|f| super::draw(f, app)).unwrap();
        let rect = app.hits.last_rect_of(super::hit::HitId::Overlay).unwrap();
        let buffer = term.backend().buffer();
        for y in rect.y + 1..rect.bottom() - 1 {
            for x in [rect.x, rect.right() - 1] {
                assert_eq!(buffer[(x, y)].symbol(), "│", "{}", term.backend());
            }
        }
        let row = |y| (rect.x + 1..rect.right() - 1).map(move |x| buffer[(x, y)].symbol());
        let rows = rect.y + 1..rect.bottom() - 1;
        rows.map(|y| row(y).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    for pictures in [false, true] {
        let mut app = open(pictures);
        app.perform(Action::OpenEmoji);
        let shown = window(&mut app);
        assert!(shown.contains(":wide_rat_"), "{shown}");
        assert!(shown.contains('…') && !shown.contains(&long), "{shown}");

        let mut app = open(pictures);
        app.perform(Action::Focus(Pane::Composer));
        for c in "hi :wide".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        let shown = window(&mut app);
        assert!(
            shown.contains(":wide_rat_") && shown.contains('…'),
            "{shown}"
        );
        // Chosen, it stands whole in the message.
        app.on_event(key(KeyCode::Tab));
        assert!(app.composer.text().contains(&format!(":{long}:")));
    }
}
