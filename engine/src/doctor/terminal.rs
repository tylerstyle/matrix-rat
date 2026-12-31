//! The sections "Terminal" and "Pictures" of the doctor's report: what this terminal can do, and
//! how pictures are drawn in it. What was not asked of the terminal is said to be so, and not
//! guessed.

use super::{Facts, Level, Section, fine, version_value, with};
use crate::config::ImageMode;
use crate::images::Protocol;

/// A value from the environment, made fit to show: one line, no control characters,
/// short. Empty becomes "not set".
fn shown(value: &str) -> String {
    let clean = crate::text::sanitize_line(value);
    let clean = clean.trim();
    if clean.is_empty() {
        return "not set".to_owned();
    }
    let mut out: String = clean.chars().take(40).collect();
    if clean.chars().count() > 40 {
        out.push('…');
    }
    out
}

fn yes_no(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

/// What a line says when the terminal could not be asked.
const NOT_ASKED: &str =
    "the terminal is asked only when matrix-rat doctor runs in it, not into a pipe";

pub(super) fn terminal(facts: &Facts) -> Section {
    let mut lines = vec![fine("matrix-rat", version_value(facts))];
    if let Some(build) = &facts.build {
        lines.push(fine("Build", build.clone()));
    }
    if let Some(target) = &facts.target {
        lines.push(fine("Target", target.clone()));
    }
    lines.extend([
        fine("TERM", shown(&facts.term)),
        fine("TERM_PROGRAM", shown(&facts.term_program)),
        match facts.size {
            Some((columns, rows)) => fine("Size", format!("{columns} x {rows}")),
            None => with("Size", "not known", Level::Fine, "not run in a terminal"),
        },
    ]);
    lines.push(if facts.no_color {
        with(
            "Colours",
            "none",
            Level::Note,
            "NO_COLOR is set: bold, dim and reverse only",
        )
    } else if facts.truecolor {
        fine("Colours", "16 million")
    } else {
        with(
            "Colours",
            "256",
            Level::Note,
            "COLORTERM does not say truecolor; themes are approximated",
        )
    });
    lines.push(match facts.keyboard_enhanced {
        Some(true) => fine("Keyboard", "extended"),
        Some(false) => with("Keyboard", "basic", Level::Note, &facts.enter_here),
        None => with("Keyboard", "not asked", Level::Note, NOT_ASKED),
    });
    lines.push(match facts.text_sizing {
        Some(true) => fine("Big emoji", "drawn (kitty's text sizing)"),
        Some(false) => with(
            "Big emoji",
            "not drawn",
            Level::Note,
            if facts.multiplexer {
                "tmux, zellij and screen do not pass larger text on"
            } else {
                "this terminal does not draw text larger; emoji stay at normal size"
            },
        ),
        None => with("Big emoji", "not asked", Level::Note, NOT_ASKED),
    });
    lines.push(if facts.mouse {
        fine("Mouse", "captured")
    } else {
        with(
            "Mouse",
            "off",
            Level::Note,
            "turned off in the settings; the terminal selects text itself",
        )
    });
    match facts.focus_reports {
        Some(true) => lines.push(fine("Window focus reports", "seen")),
        Some(false) => lines.push(with(
            "Window focus reports",
            "none yet",
            Level::Fine,
            "switch to another window and back to see; without them the window counts as \
             in front",
        )),
        None => {}
    }
    lines.push(fine("tmux, zellij or screen", yes_no(facts.multiplexer)));
    lines.push(fine("Over SSH", yes_no(facts.ssh)));
    Section {
        title: "Terminal",
        lines,
    }
}

pub(super) fn pictures(facts: &Facts) -> Section {
    let setting = match facts.image_mode {
        ImageMode::Auto => "auto",
        ImageMode::Halfblocks => "halfblocks",
        ImageMode::Off => "off",
    };
    let mut lines = vec![fine("Setting", setting)];
    let Some(graphics) = facts.graphics else {
        lines.push(with("Shown as", "not asked", Level::Note, NOT_ASKED));
        return Section {
            title: "Pictures",
            lines,
        };
    };
    lines.push(match (facts.image_mode, graphics.protocol) {
        (ImageMode::Off, _) | (_, None) => with(
            "Shown as",
            "not shown",
            Level::Note,
            "pictures are turned off in the settings",
        ),
        (_, Some(Protocol::Kitty { .. })) => fine("Shown as", "real pictures (kitty graphics)"),
        (ImageMode::Halfblocks, Some(Protocol::Halfblocks)) => with(
            "Shown as",
            "coloured blocks",
            Level::Fine,
            "chosen in the settings",
        ),
        (ImageMode::Auto, Some(Protocol::Halfblocks)) => with(
            "Shown as",
            "coloured blocks",
            Level::Note,
            if facts.multiplexer {
                "inside tmux, zellij or screen real pictures are not reliable"
            } else if facts.placeholders_broken {
                "this terminal's support for kitty graphics is not reliable"
            } else {
                "the terminal did not offer kitty graphics; O opens a picture in the system's viewer"
            },
        ),
    });
    if let Some(Protocol::Kitty { animate, .. }) = graphics.protocol {
        lines.push(if animate {
            fine("GIFs", "play in the chat")
        } else {
            with(
                "GIFs",
                "stand still",
                Level::Note,
                "the terminal did not take a picture of two frames; kitty and Ghostty 1.4 do",
            )
        });
    }
    if graphics.protocol.is_some() {
        lines.push(fine(
            "Cell size",
            format!("{} x {} px", graphics.font.0, graphics.font.1),
        ));
    }
    Section {
        title: "Pictures",
        lines,
    }
}

#[cfg(test)]
mod tests;
