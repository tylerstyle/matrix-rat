//! What the section "Caches" says in the terminal and in the browser: measured, under way, or not
//! to be had.

use super::*;
use crate::doctor::tests::{kitty_desktop, line};
use crate::doctor::{BrowserPush, BrowserVoice, Facts, Popup, Report, sample};

// --- The caches (docs/developers/WEB-PHASE-3.md, B4) -----------------------------------------

fn with_caches(platform: Platform, caches: Caches) -> Report {
    let mut facts = sample();
    facts.platform = platform;
    facts.caches = Some(caches);
    Report::new(&facts)
}

fn lines_of<'a>(report: &'a Report, title: &str) -> &'a [Line] {
    &report
        .sections
        .iter()
        .find(|section| section.title == title)
        .unwrap_or_else(|| panic!("no section {title}"))
        .lines
}

fn value_of(report: &Report, label: &str) -> String {
    line(report, label).value.clone()
}

const NONE: Caches = Caches {
    stores: None,
    media: None,
    browser_origin: None,
};

#[test]
fn nothing_measured_has_no_caches_section_and_the_command_line_stays_as_it_was() {
    let report = Report::new(&sample());
    assert!(report.sections.iter().all(|s| s.title != "Caches"));
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(
        titles,
        ["Terminal", "Pictures", "Desktop", "Keys and config"]
    );
    // A measurement that was not asked for adds nothing either.
    let report = with_caches(Platform::Terminal, NONE);
    assert!(lines_of(&report, "Caches").is_empty());
}

#[test]
fn the_terminal_shows_all_five_sizes_and_their_total() {
    let sizes = StoreSizes {
        state: Some(2_400_000),
        crypto: Some(180_000),
        event_cache: Some(15_000_000),
        media: Some(1_200_000_000),
        search_index: Some(90_000),
    };
    let report = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(
        titles,
        [
            "Terminal",
            "Pictures",
            "Desktop",
            "Caches",
            "Keys and config"
        ]
    );
    assert_eq!(value_of(&report, "State"), "2.4 MB");
    assert_eq!(value_of(&report, "Crypto"), "180 kB");
    assert_eq!(value_of(&report, "Event cache"), "15 MB");
    assert_eq!(value_of(&report, "Media cache"), "1.2 GB");
    assert_eq!(value_of(&report, "Search index"), "90 kB");
    assert_eq!(value_of(&report, "Total"), "1.2 GB");
    assert_eq!(report.missing(), 0);
}

#[test]
fn a_size_the_store_did_not_report_is_not_a_zero() {
    let sizes = StoreSizes {
        state: Some(5_000),
        crypto: Some(6_000),
        event_cache: None,
        media: Some(7_000),
        search_index: None,
    };
    let report = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "Event cache"), "not available");
    assert_eq!(value_of(&report, "Search index"), "not available");
    assert_eq!(line(&report, "Event cache").level, Level::Note);
    assert!(
        report
            .sections
            .iter()
            .flat_map(|s| &s.lines)
            .all(|l| l.label != "Total")
    );
    assert!(!report.as_text().contains("0 B"), "{}", report.as_text());
    assert_eq!(report.missing(), 0);
}

#[test]
fn a_measurement_under_way_or_lost_says_so() {
    let pending = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Pending),
            media: Some(Measure::Pending),
            browser_origin: None,
        },
    );
    assert_eq!(value_of(&pending, "Stores"), "measuring…");
    assert_eq!(value_of(&pending, "Cached media"), "measuring…");
    let lost = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Unavailable),
            media: Some(Measure::Unavailable),
            browser_origin: None,
        },
    );
    assert_eq!(value_of(&lost, "Stores"), "not available");
    assert_eq!(value_of(&lost, "Cached media"), "not available");
    assert_eq!(lost.missing(), 0);
    // In the browser the stores' line is the media cache's.
    let browser = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Pending),
            ..NONE
        },
    );
    assert_eq!(value_of(&browser, "Media cache"), "measuring…");
}

#[test]
fn the_browser_shows_the_media_cache_and_says_what_it_cannot_measure() {
    let sizes = StoreSizes {
        media: Some(3_400_000),
        ..StoreSizes::default()
    };
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(titles, ["Browser", "Caches", "Keys and config"]);
    assert_eq!(value_of(&report, "Media cache"), "3.4 MB");
    let other = line(&report, "Other stores");
    assert_eq!(other.value, "cannot be measured here");
    let hint = other.hint.as_deref().unwrap();
    assert!(hint.contains("state, crypto and event cache"), "{hint}");
    let text = report.as_text();
    assert!(!text.contains("0 B"), "{text}");
    assert!(
        report
            .sections
            .iter()
            .flat_map(|s| &s.lines)
            .all(|l| l.label != "State")
    );
    assert_eq!(report.missing(), 0);
    // No media size either: said, not zero.
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(StoreSizes::default())),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "Media cache"), "not available");
    // The browser's doctor surfaces video playback and voice recording capabilities
    // without reporting any missing desktop tool.
    let mut cap_facts = Facts::nothing_here();
    cap_facts.browser_video = Some(
        crate::video::Formats::default()
            .with(crate::video::Format::Mp4, true)
            .with(crate::video::Format::Webm, true),
    );
    cap_facts.browser_voice = BrowserVoice::Off;
    let cap_report = Report::new(&cap_facts);
    assert_eq!(value_of(&cap_report, "Videos"), "in the page (MP4, WebM)");
    assert_eq!(value_of(&cap_report, "Voice recording"), "off");
    assert_eq!(cap_report.missing(), 0);
    cap_facts.browser_voice = BrowserVoice::On;
    assert_eq!(
        value_of(&Report::new(&cap_facts), "Voice recording"),
        "on (WebM/Opus -> Ogg/Opus)"
    );
    cap_facts.browser_video = Some(crate::video::Formats::default());
    cap_facts.browser_voice = BrowserVoice::Unsupported;
    let unsup_report = Report::new(&cap_facts);
    assert_eq!(value_of(&unsup_report, "Videos"), "not available");
    assert_eq!(value_of(&unsup_report, "Voice recording"), "not available");
    assert_eq!(unsup_report.missing(), 0);
    // Notifications when closed: a line in the browser only where the app gives
    // one, with what to do or why not.
    assert!(
        unsup_report
            .sections
            .iter()
            .flat_map(|section| &section.lines)
            .all(|line| line.label != "Notifications when closed")
    );
    cap_facts.browser_push = Some(BrowserPush {
        value: "not offered",
        hint: Some("your server offers no push for this app"),
    });
    let push_report = Report::new(&cap_facts);
    let push = line(&push_report, "Notifications when closed");
    assert_eq!(push.value, "not offered");
    assert_eq!(
        push.hint.as_deref(),
        Some("your server offers no push for this app")
    );
    assert_eq!(push_report.missing(), 0);
    cap_facts.browser_push = Some(BrowserPush {
        value: "on",
        hint: None,
    });
    let push_report = Report::new(&cap_facts);
    assert_eq!(
        line(&push_report, "Notifications when closed").level,
        Level::Fine
    );
    // A store that does tell its size is shown, and not named as unmeasured.
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(StoreSizes {
                state: Some(1_500),
                media: Some(0),
                ..StoreSizes::default()
            })),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "State"), "1.5 kB");
    assert_eq!(value_of(&report, "Media cache"), "0 B");
    assert!(
        line(&report, "Other stores")
            .hint
            .as_deref()
            .unwrap()
            .contains("crypto and event cache")
    );
}

#[test]
fn the_sites_storage_is_the_browsers_estimate() {
    let site = |origin| {
        value_of(
            &with_caches(
                Platform::Browser,
                Caches {
                    browser_origin: Some(origin),
                    ..NONE
                },
            ),
            "Site storage",
        )
    };
    let estimate = |usage, quota| Measure::Ready(StorageEstimate { usage, quota });
    assert_eq!(site(Measure::Pending), "measuring…");
    assert_eq!(site(Measure::Unavailable), "not available");
    assert_eq!(site(estimate(None, None)), "not available");
    assert_eq!(
        site(estimate(Some(25_000_000), Some(60_000_000_000))),
        "25 MB of 60 GB"
    );
    assert_eq!(site(estimate(Some(1_200), None)), "1.2 kB used");
    assert_eq!(site(estimate(None, Some(2_000_000))), "up to 2.0 MB");
}

#[test]
fn the_cached_media_says_how_many_and_how_big_without_a_name() {
    let media = |metrics| {
        line(
            &with_caches(
                Platform::Terminal,
                Caches {
                    media: Some(Measure::Ready(metrics)),
                    ..NONE
                },
            ),
            "Cached media",
        )
        .clone()
    };
    let none = media(MediaCacheMetrics::default());
    assert_eq!(none.value, "0 B (0 items)");
    assert_eq!(none.hint, None);
    let one = media(MediaCacheMetrics {
        total_count: 1,
        total_size: 42_000,
        images: MediaKindUsage {
            count: 1,
            size: 42_000,
        },
        ..MediaCacheMetrics::default()
    });
    assert_eq!(one.value, "42 kB (1 item)");
    assert_eq!(one.hint.as_deref(), Some("1 image (42 kB)"));
    let many = media(MediaCacheMetrics {
        total_count: 12,
        total_size: 1_400_000,
        images: MediaKindUsage {
            count: 9,
            size: 900_000,
        },
        videos: MediaKindUsage {
            count: 1,
            size: 400_000,
        },
        audio: MediaKindUsage::default(),
        files: MediaKindUsage {
            count: 2,
            size: 100_000,
        },
    });
    assert_eq!(many.value, "1.4 MB (12 items)");
    assert_eq!(
        many.hint.as_deref(),
        Some("9 images (900 kB), 1 video (400 kB), 2 files (100 kB)")
    );
}

#[test]
fn the_caches_leave_nothing_private_in_debug_output() {
    let caches = Caches {
        stores: Some(Measure::Ready(StoreSizes {
            state: Some(1),
            crypto: Some(2),
            event_cache: None,
            media: Some(4),
            search_index: None,
        })),
        media: Some(Measure::Ready(MediaCacheMetrics::default())),
        browser_origin: Some(Measure::Pending),
    };
    let mut facts = kitty_desktop();
    facts.term = "private-terminal-name".to_owned();
    facts.caches = Some(caches);
    let popup = Popup::with_generation(facts, 3);
    let shown = format!("{caches:?} {popup:?}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(shown.contains("generation: 3"), "{shown}");
    // A measurement that arrives is put in and the report made again.
    let mut popup = popup;
    popup.update_caches(|c| c.browser_origin = Some(Measure::Unavailable));
    assert_eq!(value_of(&popup.report, "Site storage"), "not available");
}
