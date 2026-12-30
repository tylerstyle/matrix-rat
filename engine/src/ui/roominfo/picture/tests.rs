use crate::lineedit::LineEdit;
use crate::manage::SettingSubview;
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
