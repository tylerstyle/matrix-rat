//! The help with its list of keys, and the editor of the keys: every key can be reached in a low
//! window, the title says where one is, and the version stands in its border and in the report of
//! the doctor. One test goes on to the window in which a chat or a room is begun, on a phone.

use super::*;

#[test]
fn help_overlay() {
    let mut app = App::demo();
    app.perform(Action::ToggleHelp);
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn keybinds_editor_and_vim_help() {
    let mut app = App::demo();
    app.perform(Action::OpenSettings);
    // Move to Setting::Keys and press Enter to open the key-bindings editor.
    app.perform(Action::Setting(crate::modal::Setting::Keys));
    insta::assert_snapshot!("keybinds_editor", render(&mut app, 100, 30));

    // Select "Next pane" (Tab) -> Capture -> press Ctrl-Q -> no, press Alt-E -> conflict prompt.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key_mod(KeyCode::Char('e'), KeyModifiers::ALT));
    insta::assert_snapshot!("keybinds_conflict", render(&mut app, 100, 30));

    // Switch to vim preset, close editor, open F1 help overlay to inspect rendered vim bindings.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Right));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::ToggleHelp);
    insta::assert_snapshot!("keybinds_vim_help", render(&mut app, 100, 30));
}

#[test]
fn every_key_in_the_help_can_be_reached() {
    let mut app = App::demo();
    let last = app.keymap.bindings().last().unwrap().description;
    // When tall enough, everything is there at once; smaller windows scroll.
    app.perform(Action::ToggleHelp);
    let text = render(&mut app, 100, 60);
    for binding in app.keymap.bindings() {
        assert!(
            text.contains(binding.description),
            "{}",
            binding.description
        );
    }
    assert!(text.contains("Ctrl-Q      Quit"));
    // (The footer's "wheel scrolls" is not the scroll hint.)
    assert!(!text.contains("↑↓ scroll"));
    // In smaller windows what does not fit is a few presses away, in both
    // layouts, and the way back as well.
    for (w, h) in [(100, 32), (100, 30), (100, 24), (80, 24), (60, 12)] {
        let mut app = App::demo();
        app.perform(Action::ToggleHelp);
        let text = render(&mut app, w, h);
        assert!(text.contains("↑↓ scroll"), "{w}x{h}");
        assert!(!text.contains(last), "{w}x{h}");
        let mut seen = text;
        for _ in 0..80 {
            app.on_event(key(KeyCode::Down));
            seen.push_str(&render(&mut app, w, h));
        }
        for binding in app.keymap.bindings() {
            assert!(
                seen.contains(binding.description),
                "{w}x{h}: {}",
                binding.description
            );
        }
        assert!(render(&mut app, w, h).contains(last), "{w}x{h}");
        // Not scrolled past the end: one step up changes the view.
        let bottom = render(&mut app, w, h);
        app.on_event(key(KeyCode::Up));
        assert_ne!(render(&mut app, w, h), bottom, "{w}x{h}");
        app.on_event(key(KeyCode::Home));
        assert!(render(&mut app, w, h).contains("Next pane"), "{w}x{h}");
        // Opened again, it starts at the top.
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        app.perform(Action::ToggleHelp);
        assert_eq!(app.help_lines.scroll, 0);
    }
}

#[test]
fn the_help_pages_by_what_is_in_sight_and_its_title_says_where_it_is() {
    for (w, h) in [(100, 24), (80, 24), (40, 30)] {
        let mut app = App::demo();
        app.perform(Action::ToggleHelp);
        // The first and the last line in sight, and how many there are.
        let mut lines = |code: Option<KeyCode>| -> (usize, usize, usize) {
            if let Some(code) = code {
                app.on_event(key(code));
            }
            let text = render(&mut app, w, h);
            let (_, title) = text.split_once(" Keys · ").expect("the title says where");
            let (first, rest) = title.split_once('–').unwrap();
            let (last, rest) = rest.split_once(" of ").unwrap();
            let total = rest.split_once(' ').unwrap().0;
            let number = |text: &str| text.parse().unwrap();
            (number(first), number(last), number(total))
        };
        let (first, page, total) = lines(None);
        assert_eq!(first, 1, "{w}x{h}");
        assert!(page > 11 && total > page + 11, "{w}x{h}: {page} of {total}");
        // The last line of a page is the first of the next.
        let next = (page.min(total - page + 1), (2 * page - 1).min(total), total);
        assert_eq!(lines(Some(KeyCode::PageDown)), next, "{w}x{h}");
        assert_eq!(lines(Some(KeyCode::Down)).2, total, "{w}x{h}");
        lines(Some(KeyCode::Up));
        let end = (total - page + 1, total, total);
        assert_eq!(lines(Some(KeyCode::End)), end, "{w}x{h}");
        // Back by a page, not to the top.
        let before = (total - page + 1).saturating_sub(page - 1).max(1);
        let back = (before, before + page - 1, total);
        assert_eq!(lines(Some(KeyCode::PageUp)), back, "{w}x{h}");
        assert_eq!(lines(Some(KeyCode::End)), end, "{w}x{h}");
        assert_eq!(lines(Some(KeyCode::Home)), (1, page, total), "{w}x{h}");
    }
}

#[test]
fn phone_round5_review_help_keybar_and_short_new_chooser() {
    use crate::manage::{NewPopup, Stage};
    use crate::modal::Modal;

    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app
    };

    // Item 2: Help keeps the shortened KEYBAR_HINT wrapped onto 2 rows at 41 and 36
    // cols even when the key list scrolls (never cut, never dropped).
    for width in [41u16, 36] {
        let mut app = make_phone();
        app.help_open = true;
        let v = render(&mut app, width, 24);
        let combined: String = v.lines().collect::<Vec<_>>().join(" ");
        assert!(
            combined.contains("Ctrl/Alt: tap = next key,")
                && combined.contains("lock, tap = release"),
            "KEYBAR_HINT must stay visible and wrapped cleanly at {width} cols:\n{v}"
        );
        assert!(
            !v.lines()
                .filter(|l| l.contains("Ctrl/Alt") || l.contains("tap = release"))
                .any(|l| l.contains('…')),
            "KEYBAR_HINT must not truncate at {width} cols:\n{v}"
        );
        insta::assert_snapshot!(format!("phone_help_keybar_{width}"), v);
    }

    // Item 3: NewPopup chooser at 36x12 never hides the selected choice:
    // - on a 36x12 screen without key bar (inner height 9), all 4 choices stay visible
    //   plus the selected choice's summary wraps;
    // - on a 36x12 phone screen with key bar + composer (inner height 4), scrolling
    //   keeps the selected choice visible for every selection 0..4;
    // - on a phone with an inner height of 2*4 + 1, unselected summaries compact to
    //   1 line with `…` while the selected choice wraps.
    for selected in 0..Stage::CHOICES.len() {
        let mut app = App::demo();
        let mut popup = NewPopup::new(Stage::Choose);
        popup.choice = selected;
        app.modal = Some(Modal::New(Box::new(popup)));
        let v = render(&mut app, 36, 12);
        for (idx, stage) in Stage::CHOICES.iter().enumerate() {
            assert!(
                v.contains(stage.title()),
                "choice {} ({}) must stay visible at 36x12 when choice {selected} is selected:\n{v}",
                idx + 1,
                stage.title()
            );
        }
        let marker = format!("› {} ", selected + 1);
        assert!(
            v.contains(&marker),
            "selected marker {marker:?} must be visible at 36x12:\n{v}"
        );

        let mut phone = make_phone();
        let mut phone_popup = NewPopup::new(Stage::Choose);
        phone_popup.choice = selected;
        phone.modal = Some(Modal::New(Box::new(phone_popup)));
        let vp = render(&mut phone, 36, 12);
        assert!(
            vp.contains(&marker) && vp.contains(Stage::CHOICES[selected].title()),
            "selected choice {} must stay visible on 36x12 phone:\n{vp}",
            selected + 1
        );
    }
    {
        // Some phone height between too short and roomy enough for every summary in
        // full: there the selected choice wraps its summary while the others compact.
        let wraps_and_compacts = |height: u16| {
            let mut app = make_phone();
            let mut popup = NewPopup::new(Stage::Choose);
            popup.choice = 3;
            app.modal = Some(Modal::New(Box::new(popup)));
            let v = render(&mut app, 36, height);
            let ok = v.contains("› 4 Create a space")
                && v.contains("A place that gathers")
                // Wrapped in full: its last word on a line of its own.
                && v.contains("to tidy ")
                && v.contains("     up ")
                && v.contains("1 Join a room")
                && v.lines()
                    .any(|line| line.contains("Search by name") && line.contains('…'));
            (ok, v)
        };
        assert!(
            (14..=30).any(|height| wraps_and_compacts(height).0),
            "no phone height where the selected summary wraps and the others compact:\n{}",
            (18..=25)
                .map(|height| format!("{height}:\n{}", wraps_and_compacts(height).1))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[test]
fn help_and_doctor_show_version_and_preview_commit() {
    use crate::platform::Platform;

    let pkg_ver = env!("CARGO_PKG_VERSION");

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_preview_commit(Some("  1a2b3c4!@#\n"));
    assert_eq!(app.version_label(), format!("{pkg_ver} · preview 1a2b3c4"));
    assert_eq!(
        app.app_version_label(),
        format!("matrix-rat {pkg_ver} · preview 1a2b3c4")
    );
    // Debug never prints raw preview_commit string.
    assert!(!format!("{app:?}").contains("1a2b3c4"));

    // Long commit is capped at 32 chars; blank/punctuation-only resets to None.
    let mut long_app = App::demo();
    long_app.set_preview_commit(Some(&"a".repeat(40)));
    assert_eq!(
        long_app.version_label(),
        format!("{pkg_ver} · preview {}", "a".repeat(32))
    );
    long_app.set_preview_commit(Some("  !!!  "));
    assert_eq!(long_app.version_label(), pkg_ver);

    // Help top-right border shows version without adding vertical rows, wide & narrow.
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut help_app = App::demo();
        help_app.set_platform(platform);
        help_app.help_open = true;
        let screen = render(&mut help_app, 100, 30);
        let top = screen.lines().next().unwrap();
        assert!(
            top.contains("Keys") && top.contains(&format!("matrix-rat {pkg_ver}")),
            "{platform:?} help top border:\n{top}"
        );
    }

    let mut preview_help = App::demo();
    preview_help.set_platform(Platform::Browser);
    preview_help.set_preview_commit(Some("1a2b3c4"));
    preview_help.help_open = true;
    let wide_help = render(&mut preview_help, 100, 30);
    let wide_top = wide_help.lines().next().unwrap();
    assert!(
        wide_top.contains(&format!("matrix-rat {pkg_ver} · preview 1a2b3c4")),
        "wide preview help top border:\n{wide_top}"
    );

    preview_help.set_key_bar(true);
    let narrow_help = render(&mut preview_help, 36, 23);
    let narrow_top = narrow_help
        .lines()
        .find(|l| l.contains("Keys"))
        .expect("narrow help top border");
    assert!(
        narrow_top.contains("Keys") && narrow_top.contains(pkg_ver),
        "narrow preview help must keep Keys and version:\n{narrow_top}"
    );

    // Doctor includes preview commit when set.
    let mut doc_app = App::demo();
    doc_app.set_platform(Platform::Browser);
    doc_app.set_preview_commit(Some("1a2b3c4"));
    doc_app.perform(Action::Doctor);
    let doc_screen = render(&mut doc_app, 100, 30);
    assert!(
        doc_screen.contains(&format!("{pkg_ver} · preview 1a2b3c4")),
        "browser doctor must include preview commit:\n{doc_screen}"
    );
}
