//! What the sections "Terminal" and "Pictures" say of a terminal that can do less, or was not
//! asked.

use super::*;
use crate::doctor::Report;
use crate::doctor::tests::{has_line, kitty_desktop, line};
use crate::images::Graphics;
use crate::platform::Platform;

#[test]
fn blocks_say_why() {
    let mut facts = kitty_desktop();
    facts.graphics = Some(Graphics::halfblocks());
    let why = |facts: &Facts| line(&Report::new(facts), "Shown as").hint.clone().unwrap();
    assert!(why(&facts).contains("did not offer"));
    facts.placeholders_broken = true;
    assert!(why(&facts).contains("not reliable"));
    facts.multiplexer = true;
    assert!(why(&facts).contains("tmux"));
    facts.image_mode = ImageMode::Halfblocks;
    assert!(why(&facts).contains("settings"));
    facts.image_mode = ImageMode::Off;
    facts.graphics = Some(Graphics::off());
    let report = Report::new(&facts);
    assert_eq!(line(&report, "Shown as").value, "not shown");
    // No pictures, no cell size to speak of.
    assert!(!has_line(&report, "Cell size"));
}

#[test]
fn whether_big_emoji_are_drawn_is_said_and_why_not() {
    let mut facts = kitty_desktop();
    facts.text_sizing = Some(true);
    let report = Report::new(&facts);
    assert_eq!(
        line(&report, "Big emoji").value,
        "drawn (kitty's text sizing)"
    );
    // Not in this terminal: a note, nothing is missing for it.
    facts.text_sizing = Some(false);
    facts.multiplexer = false;
    let report = Report::new(&facts);
    let sizing = line(&report, "Big emoji");
    assert_eq!(
        (sizing.value.as_str(), sizing.level),
        ("not drawn", Level::Note)
    );
    assert!(sizing.hint.as_deref().unwrap().contains("this terminal"));
    facts.multiplexer = true;
    let report = Report::new(&facts);
    let sizing = line(&report, "Big emoji");
    assert!(sizing.hint.as_deref().unwrap().contains("tmux"));
    // The page draws them in the browser.
    facts.platform = Platform::Browser;
    assert!(!has_line(&Report::new(&facts), "Big emoji"));
}

#[test]
fn whether_gifs_play_is_said_where_real_pictures_are_shown() {
    let mut facts = kitty_desktop();
    let kitty = |animate| crate::images::Graphics {
        protocol: Some(crate::images::Protocol::Kitty {
            compress: true,
            animate,
        }),
        font: (9, 18),
    };
    facts.graphics = Some(kitty(true));
    assert_eq!(line(&Report::new(&facts), "GIFs").value, "play in the chat");
    // An older Ghostty, or WezTerm.
    facts.graphics = Some(kitty(false));
    let report = Report::new(&facts);
    let gifs = line(&report, "GIFs");
    assert_eq!(
        (gifs.value.as_str(), gifs.level),
        ("stand still", Level::Note)
    );
    assert!(gifs.hint.as_deref().unwrap().contains("Ghostty 1.4"));
    // Half blocks have a line that says why.
    facts.graphics = Some(crate::images::Graphics::halfblocks());
    assert!(!has_line(&Report::new(&facts), "GIFs"));
}

#[test]
fn what_the_terminal_was_not_asked_says_so() {
    let mut facts = kitty_desktop();
    facts.size = None;
    facts.keyboard_enhanced = None;
    facts.text_sizing = None;
    facts.graphics = None;
    facts.focus_reports = None;
    let report = Report::new(&facts);
    assert_eq!(line(&report, "Keyboard").value, "not asked");
    assert_eq!(line(&report, "Big emoji").value, "not asked");
    assert_eq!(line(&report, "Shown as").value, "not asked");
    assert_eq!(line(&report, "Size").value, "not known");
    assert!(!has_line(&report, "Cell size"));
    assert!(!has_line(&report, "Window focus reports"));
    // Nothing is missing for that: it was only not looked at.
    assert_eq!(report.missing(), 0);
}

#[test]
fn values_from_the_environment_are_cleaned_and_cut() {
    let mut facts = kitty_desktop();
    facts.term = format!("evil\x1b[31m{}", "x".repeat(100));
    let report = Report::new(&facts);
    let term = &line(&report, "TERM").value;
    assert!(
        !term.contains('\x1b') && term.chars().count() <= 41,
        "{term}"
    );
}
