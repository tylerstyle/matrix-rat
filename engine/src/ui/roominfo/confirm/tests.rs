use std::collections::BTreeMap;

use crate::lineedit::LineEdit;
use crate::manage::{Click, SettingSubview};
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::pills::tests::rows_with;
use crate::ui::roominfo::hit;
use crate::ui::roominfo::tests::{info_of, setting_page, shown};

/// The one thing to know before it is done. Only a window of three lines lacks it while it has
/// something else to tell: the others are the field and the buttons.
#[test]
fn that_encryption_cannot_be_undone_is_said_whole_in_every_window() {
    let long = ["The homeserver could not turn it on just now"; 4].join(": ");
    let mut wrong: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (error, busy) in [
        (None, None),
        (Some("The homeserver said no."), None),
        (Some(long.as_str()), None),
        (None, Some("Saving…")),
    ] {
        for (phone, widths) in [(false, 22..=100), (true, 22..=45)] {
            let page = SettingSubview::EncryptConfirm {
                confirm: LineEdit::default(),
                focus: 0,
                error: error.map(str::to_owned),
            };
            let mut app = setting_page(page, phone, busy);
            let mut drawn = 0;
            for size in widths.flat_map(|width| (7..=24).map(move |height| (width, height))) {
                let Some(shown) = shown(&mut app, size) else {
                    assert!(phone, "no window on {size:?}");
                    continue;
                };
                let (words, inside) = (shown.words, shown.inside);
                drawn += 1;
                let news = error.or(busy);
                let no_room = news.is_some() && inside.height == 3;
                let warned = ["cannot be undone.", "Can't be undone."];
                let warned = warned.iter().any(|warning| words.contains(warning));
                let mut must = |what: &'static str, is: bool| {
                    if !is {
                        let shown = format!("{size:?}, phone {phone}, {news:?}: {words}");
                        wrong.entry(what).or_default().push(shown);
                    }
                };
                must("the warning", no_room || warned);
                must(
                    "the error",
                    error.is_none() || words.contains("The homeserver"),
                );
                must(
                    "what is being done",
                    busy.is_none_or(|busy| words.contains(busy)),
                );
                must(
                    "a button",
                    words.contains(" [Turn ") && words.contains("on] ["),
                );
                must(
                    "the way out",
                    words.contains("[Cancel]") || words.contains("[Back]"),
                );
                let field = HitId::Input(InputTarget::RoomSettingEncrypt);
                let clicks = [
                    field,
                    hit(Click::SettingSlot(1)),
                    hit(Click::SettingSlot(2)),
                ];
                for click in clicks {
                    let at = app.hits.rect_of(click);
                    let inside = at.is_some_and(|at| !at.is_empty() && inside.union(at) == inside);
                    must("a click", inside == busy.is_none());
                }
            }
            assert!(drawn > 300, "{drawn} windows");
        }
    }
    for (what, screens) in &wrong {
        // From all over the sizes: the narrowest ones alone would hide the others.
        let some = screens.iter().step_by(screens.len().div_ceil(20));
        let some = some.map(String::as_str).collect::<Vec<_>>().join("\n");
        println!(
            "{what} is wrong on {} screens, among them\n{some}\n",
            screens.len()
        );
    }
    assert!(wrong.is_empty(), "{:?}", wrong.keys());
}

/// Of a long text there is a line in every window, also in one of three lines: the others are the
/// buttons and the hint, or what is told in its place.
#[test]
fn something_of_what_is_asked_can_be_read_in_every_window() {
    let upgrade = |error: Option<&str>| SettingSubview::UpgradeConfirm {
        focus: 1,
        error: error.map(str::to_owned),
        scroll: 0,
    };
    let list = || SettingSubview::ListConfirm {
        focus: 1,
        scroll: 0,
    };
    let mut wrong = Vec::new();
    for (page, space, busy, error, go) in [
        (upgrade(None), false, None, None, "[Upgrade"),
        (upgrade(None), false, Some("Upgrading…"), None, "[Upgrade"),
        (upgrade(Some("It said no.")), false, None, None, "[Upgrade"),
        (upgrade(None), false, None, Some("It said no."), "[Upgrade"),
        (list(), false, None, None, "[List"),
        (list(), false, Some("Saving…"), None, "[List"),
        (list(), true, None, None, "[List"),
        (list(), true, Some("Saving…"), None, "[List"),
        (list(), true, None, Some("It said no."), "[List"),
    ] {
        let news = match &page {
            SettingSubview::UpgradeConfirm { error, .. } => error.clone(),
            _ => None,
        };
        let news = news.or(error.or(busy).map(str::to_owned));
        for phone in [false, true] {
            let mut app = setting_page(page.clone(), phone, busy);
            let info = info_of(&mut app);
            info.space = space;
            info.error = error.map(str::to_owned);
            for size in (22..=60).flat_map(|width| (7..=24).map(move |height| (width, height))) {
                let Some(shown) = shown(&mut app, size) else {
                    assert!(phone, "no window on {size:?}");
                    continue;
                };
                let words = shown.words;
                let what = if space { " space]" } else { " room]" };
                let whole =
                    words.contains(&format!("{go}]")) || words.contains(&(go.to_owned() + what));
                let way_out = words.contains("[Cancel]") || words.contains("[Back]");
                let told = news.as_ref().is_none_or(|news| words.contains(news));
                if !(words.starts_with("This makes") && whole && way_out && told) {
                    wrong.push(format!("{size:?}, phone {phone}, {news:?}: {words}"));
                }
            }
        }
    }
    let some = wrong.iter().step_by(wrong.len().div_ceil(20).max(1));
    let some = some.collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{} screens: {some:#?}", wrong.len());
}

/// In the longest words that have the room for it, at any height: a second row for one of them
/// is a row less for what is asked.
#[test]
fn the_buttons_stand_beside_each_other() {
    let encrypt = SettingSubview::EncryptConfirm {
        confirm: LineEdit::default(),
        focus: 0,
        error: None,
    };
    let upgrade = SettingSubview::UpgradeConfirm {
        focus: 1,
        error: None,
        scroll: 0,
    };
    let list = SettingSubview::ListConfirm {
        focus: 1,
        scroll: 0,
    };
    // Each with the columns it takes.
    let encrypting = [
        (30, "[Turn encryption on]  [Cancel]"),
        (19, "[Turn on]  [Cancel]"),
        (17, "[Turn on]  [Back]"),
    ];
    let upgrading = [
        (24, "[Upgrade room]  [Cancel]"),
        (19, "[Upgrade]  [Cancel]"),
        (17, "[Upgrade]  [Back]"),
    ];
    let short = [(16, "[List]  [Cancel]"), (14, "[List]  [Back]")];
    let listing = [(21, "[List room]  [Cancel]"), short[0], short[1]];
    let listing_space = [(22, "[List space]  [Cancel]"), short[0], short[1]];
    let buttons = [hit(Click::SettingSlot(1)), hit(Click::SettingSlot(2))];
    let mut wrong = Vec::new();
    for (page, space, ways) in [
        (encrypt, false, encrypting),
        (upgrade, false, upgrading),
        (list.clone(), false, listing),
        (list, true, listing_space),
    ] {
        for phone in [false, true] {
            let mut app = setting_page(page.clone(), phone, None);
            info_of(&mut app).space = space;
            for size in (20..=60).flat_map(|width| (6..=24).map(move |height| (width, height))) {
                let Some(shown) = shown(&mut app, size) else {
                    continue;
                };
                let rows = rows_with(&shown.screen, &app.hits, &buttons);
                let fits = ways
                    .iter()
                    .find(|(columns, _)| *columns <= shown.inside.width);
                let right = match fits {
                    Some((_, words)) => rows == [*words],
                    // The shortest ones stand closer where the window is low.
                    None => rows.concat().replace(' ', "") == ways[2].1.replace(' ', ""),
                };
                if !right {
                    wrong.push(format!("{size:?}, phone {phone}: {rows:?}"));
                }
            }
        }
    }
    let some = wrong.iter().step_by(wrong.len().div_ceil(40).max(1));
    let some = some.collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{} screens: {some:#?}", wrong.len());
}

/// What became of another setting is no answer to what is asked here. An error of the room's
/// window is told: it may be what the page itself could not do.
#[test]
fn a_page_says_how_it_is_used_while_the_window_has_news_of_another_setting() {
    let encrypt = SettingSubview::EncryptConfirm {
        confirm: LineEdit::default(),
        focus: 0,
        error: None,
    };
    let upgrade = SettingSubview::UpgradeConfirm {
        focus: 2,
        error: None,
        scroll: 0,
    };
    let list = SettingSubview::ListConfirm {
        focus: 2,
        scroll: 0,
    };
    for (page, hint) in [
        (encrypt, "Type ENCRYPT in capitals, then press Enter."),
        (upgrade, "The new room opens when ready."),
        (list, "It can be taken off again later."),
    ] {
        let mut app = setting_page(page, false, None);
        info_of(&mut app).notice = Some("Guest access updated".to_owned());
        let words = shown(&mut app, (80, 24)).expect("a window").words;
        assert!(words.ends_with(hint), "{words}");
        assert!(!words.contains("Guest access"), "{words}");
        info_of(&mut app).error = Some("The homeserver said no.".to_owned());
        let words = shown(&mut app, (80, 24)).expect("a window").words;
        assert!(words.ends_with("The homeserver said no."), "{words}");
    }
}
