//! The files waiting to be sent, shown above the message text: one line each, with a
//! ✕ to take it off again (and a ▶ / ■ on recorded voice notes to listen before sending,
//! and how far it got on a video being converted).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::{HitId, HitMap};
use crate::action::Action;
use crate::app::{AudioView, ConvertView, Scope};
use crate::images::human_size;
use crate::platform::Platform;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};
use crate::upload::Chosen;

/// Rows given to waiting files at most; further files are counted in the last one.
const MAX_ROWS: usize = 4;
const PLAY: &str = " ▶ ";
const STOP: &str = " ■ ";
const CLOSE: &str = " ✕ ";
/// Cells of the bar of a video being converted.
const BAR: usize = 10;
/// The fewest cells a video's name is shortened to before the words after it give way
/// to fewer ("converting", "waiting to convert").
const MIN_NAME: usize = 8;

/// Rows needed to show `count` waiting files.
pub fn rows(count: usize) -> u16 {
    count.min(MAX_ROWS) as u16
}

#[allow(clippy::too_many_arguments)]
pub fn draw(
    frame: &mut Frame,
    files: &[Chosen],
    scope: Option<&Scope>,
    state: &crate::app::AttachState,
    audio: &crate::app::AudioState,
    platform: Platform,
    browser_voice: bool,
    theme: &Theme,
    hits: &mut HitMap,
    area: Rect,
) {
    let show_play = Action::PlayVoiceNote.available_with_voice(platform, browser_voice);
    let available = area.height as usize;
    // With more files than rows, the last row says how many are not shown.
    let listed = if files.len() > available {
        available.saturating_sub(1)
    } else {
        files.len()
    };
    for (index, file) in files.iter().take(listed).enumerate() {
        let row = Rect::new(area.x, area.y + index as u16, area.width, 1);
        let size = format!(" · {}", human_size(file.size));
        if let Some(voice) = state.voice(file) {
            // A voice message recorded here: drop size first, then the label, so
            // `🎤 0:12 ▶ ✕` stays legible and clickable at narrow widths.
            let playing = if show_play {
                audio.playing_draft(&voice.draft_key())
            } else {
                None
            };
            let play_sym = if playing.is_some() { STOP } else { PLAY };
            let controls_w = if show_play {
                width(play_sym) + width(CLOSE)
            } else {
                width(CLOSE)
            };
            let budget = (row.width as usize).saturating_sub(controls_w);
            let label = match playing {
                Some(AudioView::Playing {
                    position,
                    length,
                    paused,
                }) => {
                    let pos = crate::audio::clock(position);
                    let len = crate::audio::length(length.unwrap_or(voice.duration));
                    let tag = if paused { " paused" } else { "" };
                    let full = format!("🎤 {} · {pos} / {len}{tag}", file.name);
                    let no_name = format!("🎤 {pos} / {len}{tag}");
                    let short = format!("🎤 {pos}");
                    if width(&full) <= budget {
                        full
                    } else if width(&no_name) <= budget {
                        no_name
                    } else {
                        truncate(&short, budget)
                    }
                }
                _ => {
                    let clock = crate::audio::clock(voice.duration);
                    let full = format!("🎤 {} · {clock}{size}", file.name);
                    let no_size = format!("🎤 {} · {clock}", file.name);
                    let clock_only = format!("🎤 {clock}");
                    if width(&full) <= budget {
                        full
                    } else if width(&no_size) <= budget {
                        no_size
                    } else {
                        truncate(&clock_only, budget)
                    }
                }
            };
            let label_width = (width(&label) as u16).min(row.width);
            frame.render_widget(
                Line::from(Span::styled(label, theme.style(Role::Banner))),
                row,
            );
            let close_x = if show_play {
                let play = Rect::new(row.x + label_width, row.y, width(play_sym) as u16, 1);
                if play.right() <= row.right() {
                    let id = HitId::AttachmentPlay(index);
                    let style = if playing.is_some() {
                        theme.style(Role::Link).add_modifier(Modifier::BOLD)
                    } else {
                        theme.style(Role::Link)
                    };
                    frame.render_widget(Line::from(Span::styled(play_sym, style)), play);
                    hits.add(play, id);
                }
                play.right()
            } else {
                row.x + label_width
            };
            let close = Rect::new(close_x, row.y, width(CLOSE) as u16, 1);
            if close.right() <= row.right() {
                let id = HitId::Attachment(index);
                frame.render_widget(
                    Line::from(Span::styled(CLOSE, theme.style(Role::Muted))),
                    close,
                );
                hits.add(close, id);
            }
        } else {
            let budget = (row.width as usize).saturating_sub(width(CLOSE) + 1);
            let label = match state.conversion(scope, file) {
                Some(ConvertView::Converting(share)) => converting(&file.name, share, budget),
                Some(ConvertView::Waiting) => waiting(&file.name, budget),
                Some(ConvertView::Checking) | None => {
                    let fixed = 3 + width(&size) + width(CLOSE) + 1;
                    let name = truncate(
                        &file.name,
                        (row.width as usize).saturating_sub(fixed).max(1),
                    );
                    format!("📎 {name}{size}")
                }
            };
            let label_width = (width(&label) as u16).min(row.width);
            frame.render_widget(
                Line::from(Span::styled(label, theme.style(Role::Banner))),
                row,
            );
            let close = Rect::new(row.x + label_width + 1, row.y, width(CLOSE) as u16, 1);
            if close.right() <= row.right() {
                let id = HitId::Attachment(index);
                frame.render_widget(
                    Line::from(Span::styled(CLOSE, theme.style(Role::Muted))),
                    close,
                );
                hits.add(close, id);
            }
        }
    }
    if listed < files.len() && available > 0 {
        let row = Rect::new(area.x, area.y + listed as u16, area.width, 1);
        let more = files.len() - listed;
        let label = match files.first() {
            // A single row for several files: the first by name, the rest counted.
            Some(first) if listed == 0 => {
                let icon = if state.voice(first).is_some() {
                    "🎤"
                } else {
                    "📎"
                };
                let rest = format!("  +{} more", more - 1);
                let name = truncate(
                    &first.name,
                    (row.width as usize).saturating_sub(3 + width(&rest)).max(1),
                );
                format!("{icon} {name}{rest}")
            }
            _ => format!(
                "📎 … and {more} more file{}",
                if more == 1 { "" } else { "s" }
            ),
        };
        frame.render_widget(
            Line::from(Span::styled(
                truncate(&label, row.width as usize),
                theme.style(Role::Banner),
            )),
            row,
        );
    }
}

/// The chip of a video being converted, `share` percent done (if known), in at most
/// `budget` cells: `📎 IMG_0042.MOV  converting ▕████░░░░░░▏ 42%`. Where that is too
/// wide the name is shortened first, then the word goes, then the name.
fn converting(name: &str, share: Option<u8>, budget: usize) -> String {
    let (long, short) = match share {
        Some(share) => {
            let share = share.min(100);
            let filled = usize::from(share) * BAR / 100;
            let bar = format!(
                "▕{}{}▏ {share}%",
                "█".repeat(filled),
                "░".repeat(BAR - filled)
            );
            (format!("  converting {bar}"), format!(" {bar}"))
        }
        None => ("  converting…".to_owned(), " converting…".to_owned()),
    };
    shortened(name, &long, &short, budget)
}

/// The chip of a video waiting for its turn to be converted, in at most `budget` cells:
/// `📎 IMG_0042.MOV  waiting to convert`, shortened as [`converting`]'s is.
fn waiting(name: &str, budget: usize) -> String {
    shortened(name, "  waiting to convert", " waiting…", budget)
}

/// `📎`, `name` and `long` in at most `budget` cells: the name shortened first (to no
/// fewer than [`MIN_NAME`] cells), then `short` in place of `long`, then the name gone.
fn shortened(name: &str, long: &str, short: &str, budget: usize) -> String {
    for tail in [long, short] {
        // Not even the tail fits (an empty name would fit in nothing): the next one.
        let Some(room) = budget.checked_sub(3 + width(tail)) else {
            continue;
        };
        if room >= width(name).min(MIN_NAME) {
            return format!("📎 {}{tail}", truncate(name, room));
        }
    }
    truncate(&format!("📎{short}"), budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_converting_chip_shortens_the_name_first() {
        let name = "IMG_0042.MOV";
        let full = "📎 IMG_0042.MOV  converting ▕████░░░░░░▏ 42%";
        assert_eq!(width(full), 44);
        let at = |budget| converting(name, Some(42), budget);
        assert_eq!(at(80), full);
        assert_eq!(at(44), full);
        assert_eq!(at(43), "📎 IMG_0042.M…  converting ▕████░░░░░░▏ 42%");
        assert_eq!(at(40), "📎 IMG_004…  converting ▕████░░░░░░▏ 42%");
        // The name is never cut below eight cells: the word goes first.
        assert_eq!(at(39), "📎 IMG_0042.MOV ▕████░░░░░░▏ 42%");
        assert_eq!(at(32), "📎 IMG_0042.MOV ▕████░░░░░░▏ 42%");
        assert_eq!(at(31), "📎 IMG_0042.M… ▕████░░░░░░▏ 42%");
        assert_eq!(at(28), "📎 IMG_004… ▕████░░░░░░▏ 42%");
        // Then the name.
        assert_eq!(at(27), "📎 ▕████░░░░░░▏ 42%");
        assert_eq!(at(10), "📎 ▕████░…");
        assert_eq!(at(0), "");
        // A short name is never cut to make room; the ends of the bar.
        let short = |share| converting("a.mov", Some(share), 80);
        assert_eq!(short(0), "📎 a.mov  converting ▕░░░░░░░░░░▏ 0%");
        assert_eq!(short(99), "📎 a.mov  converting ▕█████████░▏ 99%");
        assert_eq!(short(100), "📎 a.mov  converting ▕██████████▏ 100%");
        assert_eq!(short(250), short(100));
        assert_eq!(
            converting("a.mov", Some(42), 25),
            "📎 a.mov ▕████░░░░░░▏ 42%"
        );
        assert_eq!(converting("a.mov", Some(42), 24), "📎 ▕████░░░░░░▏ 42%");
        // With no length known: no bar and no number.
        assert_eq!(converting(name, None, 80), "📎 IMG_0042.MOV  converting…");
        assert_eq!(converting(name, None, 24), "📎 IMG_004…  converting…");
        assert_eq!(converting(name, None, 23), "📎 IMG_004… converting…");
        assert_eq!(converting(name, None, 22), "📎 converting…");
        assert_eq!(converting(name, None, 8), "📎 conv…");
        for budget in 0..60 {
            for share in [None, Some(0), Some(42), Some(100)] {
                assert!(width(&converting(name, share, budget)) <= budget);
                // A name of nothing too.
                assert!(width(&converting("", share, budget)) <= budget, "{budget}");
            }
            assert!(width(&waiting("", budget)) <= budget, "{budget}");
        }
        assert_eq!(converting("", None, 80), "📎   converting…");
        // Just room for the empty name's place and the tail; one cell less, the tail alone.
        assert_eq!(waiting("", 12), "📎  waiting…");
        assert_eq!(waiting("", 11), "📎 waiting…");
    }

    #[test]
    fn a_waiting_chip_shortens_as_a_converting_one() {
        let name = "IMG_0042.MOV";
        let at = |budget| waiting(name, budget);
        assert_eq!(at(80), "📎 IMG_0042.MOV  waiting to convert");
        assert_eq!(at(35), "📎 IMG_0042.MOV  waiting to convert");
        assert_eq!(at(34), "📎 IMG_0042.M…  waiting to convert");
        assert_eq!(at(31), "📎 IMG_004…  waiting to convert");
        assert_eq!(at(30), "📎 IMG_0042.MOV waiting…");
        assert_eq!(at(24), "📎 IMG_0042.MOV waiting…");
        assert_eq!(at(23), "📎 IMG_0042.M… waiting…");
        assert_eq!(at(20), "📎 IMG_004… waiting…");
        assert_eq!(at(19), "📎 waiting…");
        assert_eq!(at(6), "📎 wa…");
        assert_eq!(at(0), "");
        assert_eq!(waiting("a.mov", 80), "📎 a.mov  waiting to convert");
        for budget in 0..60 {
            assert!(width(&waiting(name, budget)) <= budget);
        }
    }
}
