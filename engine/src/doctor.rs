//! "What did the app find here?": the terminal, pictures, the desktop's helpers, keys and the
//! config, as a short report for the screen and for pasting into a bug report.
//!
//! Nothing private goes in: no paths, no names of the user's own files, no account, no server, no
//! room. Values that come from the environment (`TERM`, `TERM_PROGRAM`) are shortened and cleaned;
//! everything else is our own wording.
//!
//! The report is made from [`Facts`]: in the app from what the running app knows
//! (`App::doctor_facts`), on the command line (`matrix-rat doctor`) by [`command_line`], which
//! reads the config and asks the terminal the way the app does at start, but takes no lock, logs
//! nobody in and leaves the message store alone.
//!
//! Here are the [`Report`] itself, with its [`Line`]s, two short sections of it, and the window
//! that shows it ([`Popup`]). Every other section has a file of its own:
//!
//! | File | Holds |
//! |---|---|
//! | `doctor/facts.rs` | everything the report is made from; read it next |
//! | `doctor/terminal.rs` | "Terminal" and "Pictures" |
//! | `doctor/desktop.rs` | "Desktop": the other programs that the app uses |
//! | `doctor/browser.rs` | "Browser", which stands in the place of these three there |
//! | `doctor/caches.rs` | "Caches", and the sizes that are measured for it |
//! | `doctor/keys.rs` | "Keys and config", and which keys do nothing here |
//! | `doctor/here.rs` | looking at this machine: the environment, `PATH`, the config file, the terminal |

mod browser;
mod caches;
mod desktop;
mod facts;
#[cfg(not(target_family = "wasm"))]
mod here;
mod keys;
mod terminal;

use browser::browser;
use caches::caches;
use desktop::desktop;
use keys::keys_and_config;
use terminal::{pictures, terminal};

use crate::matrix::Security;
use crate::platform::Platform;

pub use caches::{Caches, Measure, MediaCacheMetrics, MediaKindUsage, StorageEstimate, StoreSizes};
#[cfg(test)]
pub(crate) use facts::sample;
pub use facts::{Audio, BrowserPush, BrowserVoice, Facts, Recording, Summary};
#[cfg(not(target_family = "wasm"))]
pub use here::command_line;
#[cfg(any(not(target_family = "wasm"), test))]
pub use keys::unbound;
pub use keys::{enter_here, unbound_with_voice};

/// How a line is to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// As it should be, or simply a fact.
    Fine,
    /// Works, with a limit worth knowing.
    Note,
    /// Something will not work until this is seen to.
    Missing,
}

impl Level {
    /// The mark in front of the line, on the screen and in the copied text.
    pub fn mark(self) -> char {
        match self {
            Level::Fine => ' ',
            Level::Note => '~',
            Level::Missing => '!',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub label: &'static str,
    pub value: String,
    /// The reason or what to do, when there is something to say.
    pub hint: Option<String>,
    pub level: Level,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub sections: Vec<Section>,
}

fn fine(label: &'static str, value: impl Into<String>) -> Line {
    Line {
        label,
        value: value.into(),
        hint: None,
        level: Level::Fine,
    }
}

fn with(label: &'static str, value: impl Into<String>, level: Level, hint: &str) -> Line {
    Line {
        label,
        value: value.into(),
        hint: Some(hint.to_owned()),
        level,
    }
}

impl Report {
    pub fn new(facts: &Facts) -> Self {
        let mut sections = match facts.platform {
            Platform::Terminal => vec![terminal(facts), pictures(facts), desktop(facts)],
            Platform::Browser => vec![browser(facts)],
        };
        if let Some(gone) = facts.security.as_ref().and_then(encryption) {
            sections.insert(0, gone);
        }
        if let Some(measured) = facts.caches.as_ref() {
            sections.push(caches(facts.platform, measured));
        }
        sections.push(keys_and_config(facts));
        if let Some(note) = facts.last_crash.as_ref() {
            sections.push(last_crash(note));
        }
        Self { sections }
    }

    /// The report as plain text, for the clipboard and the command line.
    pub fn as_text(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(section.title);
            out.push('\n');
            for line in &section.lines {
                out.push_str(&format!(
                    "{} {}: {}",
                    line.level.mark(),
                    line.label,
                    line.value
                ));
                if let Some(hint) = &line.hint {
                    out.push_str(&format!(" ({hint})"));
                }
                out.push('\n');
            }
        }
        out
    }

    /// How many lines say that something is missing.
    pub fn missing(&self) -> usize {
        self.sections
            .iter()
            .flat_map(|section| &section.lines)
            .filter(|line| line.level == Level::Missing)
            .count()
    }
}

fn version_value(facts: &Facts) -> String {
    match facts.preview.as_deref() {
        Some(commit) => format!("{} · preview {commit}", facts.version),
        None => facts.version.to_owned(),
    }
}

/// That nobody can encrypt for this device, in the words of the encryption settings. (What
/// else there is to say of the encryption, they say: this is what is broken.)
fn encryption(security: &Security) -> Option<Section> {
    use crate::verify::{Standing, describe, missing_keys_note};
    if security.standing() != Standing::OwnKeysGone {
        return None;
    }
    let [(label, value), ..] = describe(security);
    let note = missing_keys_note(security)?;
    Some(Section {
        title: "Encryption",
        lines: vec![with(label, value, Level::Missing, note)],
    })
}

fn last_crash(note: &crate::crash::CrashNote) -> Section {
    Section {
        title: "Last crash",
        lines: vec![
            fine("Version", note.version.clone()),
            fine("Build", note.build.clone()),
            fine("Target", note.target.clone()),
            fine("Platform", note.platform_str()),
            fine("Part", note.part.as_str()),
            with(
                "Where",
                note.location.clone(),
                Level::Note,
                "saved locally only; nothing is sent automatically",
            ),
            fine("When", note.when.clone()),
        ],
    }
}

/// The doctor's popup: the report as it was when opened, and how far it is scrolled.
#[derive(Clone)]
pub struct Popup {
    /// What the report was made from, kept so a measurement that arrives later can be
    /// put in and the report made again.
    pub facts: Facts,
    /// Which opening of the doctor asked for the measurements: an answer for another
    /// is dropped.
    pub generation: u64,
    pub report: Report,
    pub lines: crate::scroll::Text,
}

/// Hand-written, like every popup's: the report quotes the environment's `TERM`.
impl std::fmt::Debug for Popup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Popup")
            .field("sections", &self.report.sections.len())
            .field("missing", &self.report.missing())
            .field("generation", &self.generation)
            .field("scroll", &self.lines.scroll)
            .finish()
    }
}

impl Popup {
    pub fn new(facts: &Facts) -> Self {
        Self::with_generation(facts.clone(), 0)
    }

    pub fn with_generation(facts: Facts, generation: u64) -> Self {
        Self {
            report: Report::new(&facts),
            facts,
            generation,
            lines: crate::scroll::Text::default(),
        }
    }

    /// Puts a measurement that arrived into the facts and makes the report again.
    pub fn update_caches(&mut self, change: impl FnOnce(&mut Caches)) {
        if let Some(caches) = self.facts.caches.as_mut() {
            change(caches);
            self.report = Report::new(&self.facts);
        }
    }
}

#[cfg(test)]
mod tests;
