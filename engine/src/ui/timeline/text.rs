//! What a message says, in rows: its formatted text with links and custom emoji, marks before it, the
//! marker after it, and the preview of its first link.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::lay::{Lay, Layout};
use super::marker::{MISMATCH_MARK, marker, marker_lines, marker_width, push_marker};
use super::picture::{big_rows, emote_pictures};
use super::preview::{preview_rows, preview_url};
use super::row::{EmoteSpot, Free, INDENT, Row};
use super::sound::SoundRows;
use crate::highlight::Syntax;
use crate::model::{Message, MsgKind, SendState, Shield};
use crate::rich::{self, Format, Rich, Segment, WrappedRow};
use crate::text::width;
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::jumbo;

/// The label that copies a code block, at the right end of its first line.
const COPY_LABEL: &str = "copy";

/// In front of the name of a file that a click plays.
const PLAY_MARK: &str = "▶ ";

/// What stands after a message's text (see [`marker`]).
type Marker = Vec<(String, Role)>;

/// The text of a message, before it is broken into rows.
struct Text<'a> {
    i: usize,
    lay: &'a Lay<'a>,
    rich: Rich,
    /// How it looks where its format says nothing else.
    style: Style,
    /// It starts with [`PLAY_MARK`].
    playable: bool,
    /// It is an action line with a warning about its sender, who is named in it.
    mismatch: bool,
    /// What is under a spoiler shows.
    reveal: bool,
}

/// Adds the rows of the text of the message at `i` to `out`, with the links and custom emoji that it
/// wants fetched. `said`: its words, for a message without HTML; `None`: it has none, only its marker is
/// shown.
/// Gives whether the colouring of its code was cut short.
pub(super) fn text_rows(
    i: usize,
    message: &Message,
    said: Option<&str>,
    repeated_shield: bool,
    lay: &Lay,
    out: &mut Layout,
) -> bool {
    let theme = lay.theme;
    let mut rich = Rich::of(message.html.as_deref(), said.unwrap_or_default());
    let cut_short = crate::highlight::colour(&mut rich);
    let mut text = Text {
        i,
        lay,
        rich,
        style: match message.kind {
            MsgKind::Emote => Style::new().fg(theme.user_color(message.sender_key())),
            MsgKind::Notice => theme.style(Role::Muted),
            MsgKind::Undecryptable => theme.style(Role::ReplyQuote),
            // The last three never come here: they have rows of their own.
            MsgKind::Text | MsgKind::System | MsgKind::ReadMarker | MsgKind::Redacted => {
                lay.text_style
            }
        },
        playable: message.is_playable() && message.state != SendState::Failed,
        mismatch: message.kind == MsgKind::Emote && message.shield == Some(Shield::SenderMismatch),
        reveal: lay.revealed == Some(i),
    };
    text.put_marks_before(message);
    text.want_emotes(message, &mut out.emote_wants);

    let parts = marker(message, repeated_shield);
    if let Some(block) = jumbo::Block::of(message, &text.rich, lay.big, lay.body_width) {
        out.rows.extend(big_rows(i, block, parts, lay));
    } else if said.is_some() {
        text.push_rows(message, parts, &mut out.rows);
    } else if !parts.is_empty() {
        // A picture without a caption; a marker still gets its row.
        out.rows.extend(text.marker_rows(parts));
    }

    // The first link's preview, under the text.
    if let Some(view) = lay.previews
        && let Some(url) = preview_url(message, &text.rich, view)
    {
        out.wants.push((i, url.to_owned()));
        if let Some(preview) = view.store.get(url) {
            out.rows
                .extend(preview_rows(preview, i, lay.body_width, theme));
        }
    }
    cut_short
}

impl Text<'_> {
    /// Puts before the text what is not of it: the name that an action line starts with, a warning
    /// about its sender, the play mark.
    fn put_marks_before(&mut self, message: &Message) {
        let Some(first) = self.rich.lines.first_mut() else {
            return;
        };
        let play = self.playable.then(|| PLAY_MARK.to_owned());
        let warning = self.mismatch.then(|| format!("{MISMATCH_MARK} "));
        let name =
            (message.kind == MsgKind::Emote).then(|| format!("* {} ", message.sender_name()));
        let marks = [play, warning, name].into_iter().flatten();
        let segments = marks.map(|text| Segment {
            text,
            format: Format::default(),
        });
        first.segments.splice(0..0, segments);
    }

    /// Custom emoji get two cells for their picture where it is there to draw;
    /// one under a spoiler only while the message is uncovered.
    fn want_emotes(&mut self, message: &Message, wants: &mut Vec<(usize, String)>) {
        let Lay { images, emotes, .. } = *self.lay;
        if !emote_pictures(message, images, emotes.ignored) {
            return;
        }
        let mut hidden = vec![false; self.rich.emotes.len()];
        for segment in self.rich.all_segments() {
            if let Some(e) = segment.format.emote
                && segment.format.spoiler
                && !self.reveal
                && let Some(hidden) = hidden.get_mut(e)
            {
                *hidden = true;
            }
        }
        for (emote, hidden) in self.rich.emotes.iter_mut().zip(hidden) {
            if !hidden {
                emote.picture = images.emote_ready(&emote.url);
                wants.push((self.i, emote.url.clone()));
            }
        }
    }

    /// The text broken into rows, with `parts` after its last word.
    fn push_rows(&self, message: &Message, parts: Marker, rows: &mut Vec<Row>) {
        let wrapped = rich::wrap(&self.rich, self.lay.body_width);
        // A voice or audio message: its first line and its waveform change
        // while it loads or plays (they are drawn over, see `draw_rows`).
        let sound = SoundRows::of(message, &self.rich, &wrapped);
        let last = wrapped.len().saturating_sub(1);
        let mut parts = Some(parts);
        // The block the previous row belonged to, to find the first row of each.
        let mut in_block = None;
        for (n, row) in wrapped.into_iter().enumerate() {
            let first_of = row.block.filter(|b| in_block != Some(*b)).filter(|b| {
                self.rich
                    .code_blocks
                    .get(*b)
                    .is_some_and(|c| !c.text.is_empty())
            });
            in_block = row.block;
            let audio = sound.as_ref().and_then(|sound| sound.part(n, row.line));
            let mut row = self.row(row, n == 0);
            row.row.audio = audio;
            // "(edited)", "sending" and "not sent" go after the text, or on rows of
            // their own when there is no room left.
            let mut under = Vec::new();
            if n == last
                && let Some(parts) = parts.take()
            {
                under = row.push_marker(parts, self);
            }
            if let Some(block) = first_of {
                row.push_copy_label(HitId::CopyCode(self.i, block), self.lay);
            }
            rows.push(row.row);
            rows.extend(under);
        }
    }

    /// One row of the text. `first`: with the marks before it.
    fn row(&self, wrapped: WrappedRow, first: bool) -> Filled {
        let theme = self.lay.theme;
        let mut spans = vec![Span::raw(INDENT)];
        let mut hits = Vec::new();
        let mut emotes = Vec::new();
        let mut col = INDENT.len();
        if !wrapped.prefix.is_empty() {
            col += width(&wrapped.prefix);
            spans.push(Span::styled(wrapped.prefix, theme.style(Role::Muted)));
        }
        for (at, segment) in wrapped.segments.into_iter().enumerate() {
            let start = col;
            col += width(&segment.text);
            if let Some(emote) = segment.emote_box().and_then(|e| self.rich.emotes.get(e)) {
                emotes.push(EmoteSpot {
                    col: start as u16,
                    url: emote.url.clone(),
                });
            }
            if let Some(link) = segment.format.link {
                hits.push((start as u16, col as u16, HitId::Link(self.i, link)));
            }
            let (text, style) = styled(&segment, self.style, theme, self.reveal);
            if first
                && at == 0
                && let Some((mark, look, rest)) = self.mark_before(&text)
            {
                spans.push(Span::styled(mark, look));
                if !rest.is_empty() {
                    spans.push(Span::styled(rest.to_owned(), style));
                }
            } else {
                spans.push(Span::styled(text, style));
            }
        }
        let start = INDENT.len();
        if first && self.playable && col > start {
            // Under the links: a click on one of them is for that.
            hits.insert(0, (start as u16, col as u16, HitId::PlayMedia(self.i)));
        }
        Filled {
            row: Row {
                hits,
                emotes,
                ..Row::plain(Line::from(spans), Some(self.i))
            },
            col,
        }
    }

    /// The mark that the first words of the text start with, how it looks, and the words after it.
    fn mark_before<'t>(&self, text: &'t str) -> Option<(&'static str, Style, &'t str)> {
        let theme = self.lay.theme;
        if self.playable
            && let Some(rest) = text.strip_prefix(PLAY_MARK)
        {
            let look = Style {
                fg: theme.style(Role::Link).fg,
                ..Style::new()
            };
            return Some((PLAY_MARK, look.add_modifier(Modifier::BOLD), rest));
        }
        let rest = text.strip_prefix(MISMATCH_MARK).filter(|_| self.mismatch)?;
        Some((MISMATCH_MARK, theme.style(Role::Error), rest))
    }

    fn marker_rows(&self, parts: Marker) -> impl Iterator<Item = Row> {
        let (i, theme) = (self.i, self.lay.theme);
        marker_lines(parts, self.lay.body_width, |role| theme.style(role))
            .into_iter()
            .map(move |line| Row::plain(line, Some(i)))
    }
}

/// A row of the text, and how many of its columns are taken.
struct Filled {
    row: Row,
    col: usize,
}

impl Filled {
    /// Puts `parts` after the words, or gives them back as rows of their own.
    fn push_marker(&mut self, parts: Marker, text: &Text) -> Vec<Row> {
        if parts.is_empty() {
            return Vec::new();
        }
        let after = self.col + 1 + marker_width(&parts);
        if after > text.lay.max_width {
            return text.marker_rows(parts).collect();
        }
        self.col = after;
        push_marker(&mut self.row.line.spans, parts, |role| {
            text.lay.theme.style(role)
        });
        Vec::new()
    }

    /// Puts "copy" at the right end, where it fits; a click on it does `hit`.
    fn push_copy_label(&mut self, hit: HitId, lay: &Lay) {
        let label_width = width(COPY_LABEL);
        if self.col + 1 + label_width > lay.max_width {
            return;
        }
        let start = lay.max_width - label_width;
        let spans = &mut self.row.line.spans;
        spans.push(Span::raw(" ".repeat(start - self.col)));
        spans.push(Span::styled(COPY_LABEL, lay.theme.style(Role::Muted)));
        let end = (start + label_width) as u16;
        self.row.hits.push((start as u16, end, hit));
        self.row.free = Free::Before {
            text: self.col as u16,
            at: start as u16,
        };
    }
}

/// Text and style for one formatted piece.
fn styled(segment: &Segment, base: Style, theme: &Theme, reveal: bool) -> (String, Style) {
    let format = &segment.format;
    if format.spoiler && !reveal {
        // Covered until the message is selected.
        return ("▒".repeat(width(&segment.text)), theme.style(Role::Spoiler));
    }
    let mut style = base;
    if format.muted {
        style = style.patch(theme.style(Role::Muted));
    }
    if format.code {
        style = style.patch(theme.style(Role::Code));
    }
    if let Some(syntax) = format.syntax {
        style = style.patch(theme.style(match syntax {
            Syntax::Plain => Role::CodeText,
            Syntax::Keyword => Role::CodeKeyword,
            Syntax::String => Role::CodeString,
            Syntax::Comment => Role::CodeComment,
            Syntax::Constant => Role::CodeConstant,
            Syntax::Type => Role::CodeType,
            Syntax::Function => Role::CodeFunction,
        }));
    }
    if format.link.is_some() {
        style = style.patch(theme.style(Role::Link));
    }
    if let Some((r, g, b)) = format.color {
        style = style.fg(theme.color(r, g, b));
    }
    if format.spoiler {
        style = style
            .patch(theme.style(Role::Spoiler))
            .fg(base.fg.unwrap_or_default());
    }
    for (on, modifier) in [
        (format.bold, Modifier::BOLD),
        (format.italic, Modifier::ITALIC),
        (format.strike, Modifier::CROSSED_OUT),
        (format.underline, Modifier::UNDERLINED),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    (segment.text.clone(), style)
}

#[cfg(test)]
mod tests;
