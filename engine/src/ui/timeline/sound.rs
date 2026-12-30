//! A voice or audio message: which of its rows change while it loads or plays, and what they
//! show then.

use ratatui::text::Line;

use super::row::{AudioPart, INDENT, put_dot};
use crate::images::ImageStore;
use crate::model::Message;
use crate::rich::{Rich, WrappedRow};
use crate::theme::Theme;

/// What a row of the sound's message shows while it loads or plays, in `width`
/// columns (`full`: those of a row without a read marker); `None` where the row stays
/// as it is. A name too long for the first row goes on over the rows the first line
/// took; a waveform that took more than one row says all in its first, the others are
/// left empty.
pub(super) fn sound_row(
    part: AudioPart,
    view: crate::app::AudioView,
    speed: Option<crate::audio::PlaybackSpeed>,
    message: &Message,
    (width, full): (usize, usize),
    theme: &Theme,
    images: &mut ImageStore,
) -> Option<(Line<'static>, Option<(u16, u16)>)> {
    let file = message.file.as_ref()?;
    let waveform = file
        .audio
        .as_ref()
        .map_or(&[][..], |meta| meta.waveform.as_slice());
    let mut out = match (part.head, part.first) {
        (true, _) => {
            let spinner = if view == crate::app::AudioView::Loading {
                images.spinner()
            } else {
                ""
            };
            let at = crate::ui::audio::HeadRow {
                nth: usize::from(part.nth),
                of: usize::from(part.of),
                full,
            };
            let head =
                crate::ui::audio::head_row(view, file, INDENT, width, spinner, speed, theme, at);
            Some((head.line, head.speed_cols))
        }
        (false, true) => {
            crate::ui::audio::wave(view, waveform, INDENT, width, theme).map(|line| (line, None))
        }
        (false, false) => crate::ui::audio::wave(view, waveform, INDENT, width, theme)
            .map(|_| (Line::default(), None)),
    };
    if part.dot
        && let Some((line, _)) = &mut out
    {
        put_dot(line, theme);
    }
    out
}

/// Which rows of a voice or audio message change while it loads or plays: those of the first line of
/// its text, and those of its waveform.
pub(super) struct SoundRows {
    /// How many rows the first line takes.
    head: u16,
    /// The first row of the waveform, if it has one.
    wave: Option<usize>,
}

impl SoundRows {
    /// `None` for any other message. `wrapped`: the rows of its text.
    pub(super) fn of(message: &Message, rich: &Rich, wrapped: &[WrappedRow]) -> Option<Self> {
        let waveform = sound_rows(message, rich)?;
        Some(Self {
            head: wrapped.iter().filter(|row| row.line == 0).count() as u16,
            wave: waveform
                .then(|| wrapped.iter().position(|row| row.line == 1))
                .flatten(),
        })
    }

    /// What of the sound row `n` of the text shows, which is of its line `line`.
    pub(super) fn part(&self, n: usize, line: usize) -> Option<AudioPart> {
        let head = AudioPart {
            head: true,
            first: n == 0,
            nth: n as u16,
            of: self.head,
            // Both are set by who puts them there (see `receipts` and `put_dot`).
            marker: 0,
            dot: false,
        };
        match (line, self.wave) {
            (0, _) => Some(head),
            (1, Some(first)) => Some(AudioPart {
                head: false,
                first: n == first,
                nth: 0,
                of: 1,
                ..head
            }),
            _ => None,
        }
    }
}

/// For a voice or audio message that can be played here: whether the second line of its
/// text is its waveform (as `matrix::convert` writes it). `None` for any other message.
fn sound_rows(message: &Message, rich: &Rich) -> Option<bool> {
    if !message.is_sound() {
        return None;
    }
    let waveform = message
        .file
        .as_ref()?
        .audio
        .as_ref()
        .map_or(&[][..], |meta| meta.waveform.as_slice());
    let second = rich.lines.get(1).map(|line| {
        line.segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect::<String>()
    });
    Some(!waveform.is_empty() && second.is_some_and(|text| text == crate::audio::bars(waveform)))
}

#[cfg(test)]
mod tests;
