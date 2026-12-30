//! The chips under a message, one for each reaction. One made with a custom emoji shows its
//! picture, or the emoji's name, and never its address.

use ratatui::text::{Line, Span};

use super::lay::{Lay, Layout};
use super::row::{EmoteSpot, INDENT, Row};
use crate::matrix::{EmoteCatalog, is_valid_mxc};
use crate::model::{Message, MsgKind, Reaction};
use crate::rich;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;

/// How a reaction chip of ours that could not be sent ends: ✕ after its count.
const FAILED_CHIP: &str = " ✕ ";

/// Adds the reactions to the message at `i` to `out`: chips, wrapped onto further rows when they do
/// not fit. One made with a custom emoji shows its picture once it is there.
pub(super) fn reaction_rows(i: usize, message: &Message, lay: &Lay, out: &mut Layout) {
    if message.reactions.is_empty() {
        return;
    }
    let pictures = shows_pictures(message, lay);
    let empty = || Row::plain(Line::from(Span::raw(INDENT)), Some(i));
    let mut row = empty();
    let mut col = INDENT.len();
    for (r, reaction) in message.reactions.iter().enumerate() {
        let key = reaction.key.trim();
        let wanted = pictures && is_mxc_key(key) && is_valid_mxc(key);
        if wanted {
            out.emote_wants.push((i, key.to_owned()));
        }
        let (chip, picture) = chip(reaction, wanted, lay);
        let chip_width = width(&chip);
        if col + chip_width > lay.max_width && !row.hits.is_empty() {
            out.rows.push(std::mem::replace(&mut row, empty()));
            col = INDENT.len();
        }
        if picture {
            row.emotes.push(EmoteSpot {
                col: col as u16 + 1,
                url: key.to_owned(),
            });
        }
        push_chip(&mut row.line.spans, reaction, chip, lay.theme);
        let end = col + chip_width;
        row.hits
            .push((col as u16, end as u16, HitId::Reaction(i, r)));
        col = end;
        if col < lay.max_width {
            row.line.spans.push(Span::raw(" "));
            col += 1;
        }
    }
    out.rows.push(row);
}

/// Reactions stay on a message that could not be decrypted (they are not encrypted), but like its
/// text they show nothing of their pictures; nor do those of someone who is ignored.
fn shows_pictures(message: &Message, lay: &Lay) -> bool {
    lay.images.emote_pictures()
        && !matches!(message.kind, MsgKind::Redacted | MsgKind::Undecryptable)
        && !message
            .sender_id
            .as_deref()
            .is_some_and(|id| lay.emotes.ignored.contains(id))
}

/// What the chip of `reaction` says, and whether it keeps two cells for a picture. `wanted`: it is made
/// with a custom emoji whose picture may be shown.
fn chip(reaction: &Reaction, wanted: bool, lay: &Lay) -> (String, bool) {
    // A chip too wide for the pane is cut short, and then has no room for
    // the picture: it shows the name instead, as much of it as fits.
    // One of ours that could not be sent says so after its count.
    let failed = if reaction.failed { FAILED_CHIP } else { " " };
    if wanted && lay.images.emote_ready(reaction.key.trim()) {
        let pictured = format!(" {} {}{failed}", rich::EMOTE_BOX, reaction.count);
        if width(&pictured) <= lay.body_width {
            return (pictured, true);
        }
    }
    let label = reaction_label(&reaction.key, lay.emotes.catalog);
    let whole = format!(" {label} {}{failed}", reaction.count);
    (truncate(&whole, lay.body_width), false)
}

/// Adds a chip in its colours: ours, and the ✕ of one that could not be sent.
fn push_chip(spans: &mut Vec<Span<'static>>, reaction: &Reaction, chip: String, theme: &Theme) {
    let style = theme.style(if reaction.own {
        Role::ReactionOwn
    } else {
        Role::Reaction
    });
    match chip.strip_suffix(FAILED_CHIP) {
        Some(head) if reaction.failed => {
            spans.push(Span::styled(format!("{head} "), style));
            // Red, on the chip's own background.
            spans.push(Span::styled("✕", style.patch(theme.style(Role::Error))));
            spans.push(Span::styled(" ", style));
        }
        _ => spans.push(Span::styled(chip, style)),
    }
}

/// Whether a reaction is made with a custom emoji: its key is an `mxc://` address.
pub(super) fn is_mxc_key(key: &str) -> bool {
    key.trim_start()
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mxc://"))
}

/// What a reaction chip shows without a picture. A custom emoji shows by its shortcode
/// where the packs know it, and never by its address.
pub(super) fn reaction_label(key: &str, emotes: &EmoteCatalog) -> String {
    if !is_mxc_key(key) {
        return key.to_owned();
    }
    match emotes.shortcode_for_url(key.trim()) {
        Some(code) => format!(":{code}:"),
        None => rich::EMOTICON_PLACEHOLDER.to_owned(),
    }
}

#[cfg(test)]
mod tests;
