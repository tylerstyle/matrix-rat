//! What the tests of the report's sections share: the facts of a well equipped desktop, and finding
//! a line by its label. The tests here are those of the whole report and of its window.

use super::*;

pub(super) fn kitty_desktop() -> Facts {
    sample()
}

pub(super) fn line<'a>(report: &'a Report, label: &str) -> &'a Line {
    report
        .sections
        .iter()
        .flat_map(|section| &section.lines)
        .find(|line| line.label == label)
        .unwrap_or_else(|| panic!("no line {label}"))
}

pub(super) fn has_line(report: &Report, label: &str) -> bool {
    report
        .sections
        .iter()
        .flat_map(|section| &section.lines)
        .any(|line| line.label == label)
}

#[test]
fn a_well_equipped_desktop_has_nothing_missing() {
    let report = Report::new(&kitty_desktop());
    assert_eq!(report.missing(), 0, "{}", report.as_text());
    assert_eq!(
        line(&report, "Shown as").value,
        "real pictures (kitty graphics)"
    );
    assert_eq!(line(&report, "Notifications").value, "desktop service");
    assert_eq!(line(&report, "TERM_PROGRAM").value, "not set");
    let text = report.as_text();
    assert!(
        text.starts_with("Terminal\n  matrix-rat: 1.2.3\n"),
        "{text}"
    );
    assert!(text.contains("\n\nPictures\n"), "{text}");
}

#[test]
fn the_popup_scrolls_and_its_debug_output_quotes_nothing() {
    let mut facts = kitty_desktop();
    facts.term = "private-terminal-name".to_owned();
    let mut popup = Popup::new(&facts);
    popup.lines.wheel(-3);
    assert_eq!(popup.lines.scroll, 0);
    popup.lines.wheel(5);
    assert_eq!(popup.lines.scroll, 5);
    let debug = format!("{popup:?}");
    assert!(!debug.contains("private"), "{debug}");
}

#[test]
fn doctor_report_includes_preview_commit_when_present() {
    let mut facts = Facts::nothing_here();
    facts.preview = Some("1a2b3c4".to_owned());
    let text = Report::new(&facts).as_text();
    assert!(
        text.contains(&format!("matrix-rat: {} · preview 1a2b3c4", facts.version)),
        "{text}"
    );
}
