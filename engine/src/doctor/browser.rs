//! The section "Browser" of the doctor's report, which takes the place of the terminal's, the
//! pictures' and the desktop's there: what this browser can do, and what the app does not offer in
//! a page.

use super::{BrowserVoice, Facts, Level, Section, fine, version_value, with};
use crate::notify::NotifyMode;

pub(super) fn browser(facts: &Facts) -> Section {
    let mut lines = vec![fine("matrix-rat", version_value(facts))];
    if let Some(build) = &facts.build {
        lines.push(fine("Build", build.clone()));
    }
    if let Some(target) = &facts.target {
        lines.push(fine("Target", target.clone()));
    }
    lines.extend([
        match facts.size {
            Some((columns, rows)) => fine("Grid size", format!("{columns} x {rows}")),
            None => with("Grid size", "not known", Level::Fine, "not drawn yet"),
        },
        if facts.no_color {
            with("Colours", "none", Level::Note, "bold, dim and reverse only")
        } else {
            fine("Colours", "16 million")
        },
        match facts.notifications {
            NotifyMode::Off => with(
                "Notifications",
                "off",
                Level::Note,
                "turned off in the settings",
            ),
            NotifyMode::Auto | NotifyMode::Desktop | NotifyMode::Terminal => {
                fine("Notifications", "browser (while the app is open)")
            }
        },
    ]);
    if let Some(push) = facts.browser_push {
        const LABEL: &str = "Notifications when closed";
        lines.push(match push.hint {
            None => fine(LABEL, push.value),
            Some(hint) => with(LABEL, push.value, Level::Note, hint),
        });
    }
    if facts.do_not_disturb {
        lines.push(with(
            "Do not disturb",
            "on",
            Level::Note,
            "nothing is announced until it is turned off",
        ));
    }
    lines.push(fine("Pictures", "coloured blocks"));
    lines.push(match facts.browser_video.filter(|f| !f.is_empty()) {
        Some(formats) => {
            let names: Vec<&'static str> = crate::video::Format::ALL
                .into_iter()
                .filter(|&fmt| formats.can(fmt))
                .map(crate::video::Format::name)
                .collect();
            fine("Videos", format!("in the page ({})", names.join(", ")))
        }
        None => with(
            "Videos",
            "not available",
            Level::Note,
            "this browser cannot play videos in the page; Download still works",
        ),
    });
    lines.push(match facts.browser_voice {
        BrowserVoice::On => fine("Voice recording", "on (WebM/Opus -> Ogg/Opus)"),
        BrowserVoice::Off => with(
            "Voice recording",
            "off",
            Level::Note,
            "available in this browser; turn on in Settings",
        ),
        BrowserVoice::Unsupported => with(
            "Voice recording",
            "not available",
            Level::Note,
            "requires MediaRecorder with WebM/Opus",
        ),
    });
    lines.push(fine("Storage", "the browser's storage"));
    lines.push(with(
        "Key export and import",
        "not available",
        Level::Note,
        "use the terminal app or another client; keys come through the key backup",
    ));
    Section {
        title: "Browser",
        lines,
    }
}
