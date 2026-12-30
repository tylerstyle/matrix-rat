use crate::lineedit::LineEdit;
use crate::manage::{Click, SettingSubview};
use crate::ui::pills::tests::rows_with;
use crate::ui::roominfo::hit;
use crate::ui::roominfo::tests::{info_of, setting_page, shown};

fn page() -> SettingSubview {
    SettingSubview::Picture {
        path: LineEdit::default(),
        focus: 0,
        error: None,
        notice: None,
        picked: None,
    }
}

/// In the longest words that have the room for it, at any height. On a phone `[Back]` stood by
/// itself below two long ones.
#[test]
fn the_buttons_stand_beside_each_other() {
    // Each with the columns it takes.
    let set = [
        (39, "[Set picture]  [Remove picture]  [Back]"),
        (31, "[Set picture]  [Remove]  [Back]"),
        (23, "[Set]  [Remove]  [Back]"),
    ];
    let none = [(21, "[Set picture]  [Back]"), (13, "[Set]  [Back]")];
    let mut wrong = Vec::new();
    for (url, ways, slots) in [
        (Some("mxc://example.org/pic"), &set[..], &[1, 2, 3][..]),
        (None, &none[..], &[1, 3][..]),
    ] {
        let buttons = slots.iter().map(|slot| hit(Click::SettingSlot(*slot)));
        let buttons = buttons.collect::<Vec<_>>();
        for phone in [false, true] {
            let mut app = setting_page(page(), phone, None);
            let details = info_of(&mut app).details.as_mut().unwrap();
            details.avatar_url = url.map(str::to_owned);
            for size in (20..=60).flat_map(|width| (6..=24).map(move |height| (width, height))) {
                let Some(shown) = shown(&mut app, size) else {
                    continue;
                };
                let rows = rows_with(&shown.screen, &app.hits, &buttons);
                let room = shown.inside.width;
                // Three have no room in one row of the narrowest windows.
                let fits = ways.iter().find(|(columns, _)| *columns <= room);
                if fits.is_some_and(|(_, words)| rows != [*words]) {
                    wrong.push(format!("{size:?}, phone {phone}: {rows:?}"));
                }
            }
        }
    }
    let some = wrong.iter().step_by(wrong.len().div_ceil(40).max(1));
    let some = some.collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{} screens: {some:#?}", wrong.len());
}

/// This page, unlike those that ask before they do something, has a line for it.
#[test]
fn what_became_of_another_setting_is_told_below_the_field() {
    let mut app = setting_page(page(), false, None);
    let words = shown(&mut app, (80, 24)).expect("a window").words;
    assert!(words.ends_with("Enter submits · Esc goes back"), "{words}");
    info_of(&mut app).notice = Some("Guest access updated".to_owned());
    let words = shown(&mut app, (80, 24)).expect("a window").words;
    assert!(words.ends_with("Guest access updated"), "{words}");
}
