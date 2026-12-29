//! How much of what the status line has to say fits into a width: said shorter from the end
//! on, then left out from the end. What is measured here is what is drawn, piece by piece.

use super::items::{Item, Segs};
use crate::text::{truncate, width};
use crate::ui::hit::HitId;

/// Columns between two items.
pub(super) const GAP: usize = 2;

/// An item in the words that were chosen for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Piece {
    pub(super) segs: Segs,
    /// What a click on it does.
    pub(super) hit: Option<HitId>,
}

impl Piece {
    pub(super) fn long(item: Item) -> Self {
        Self {
            segs: item.long,
            hit: item.hit,
        }
    }

    pub(super) fn short(item: Item) -> Self {
        Self {
            segs: item.short,
            hit: item.hit,
        }
    }

    pub(super) fn width(&self) -> usize {
        segs_width(&self.segs)
    }
}

pub(super) fn segs_width(segs: &Segs) -> usize {
    segs.iter().map(|(text, _)| width(text)).sum()
}

/// The columns that `pieces` take, with the gaps between them.
pub(super) fn total(pieces: &[Piece]) -> usize {
    pieces.iter().map(Piece::width).sum::<usize>() + pieces.len().saturating_sub(1) * GAP
}

/// Every item in its long words, or, from the last on, in its short ones until all fits into
/// `room` columns. It may not even then: see [`total`].
pub(super) fn fit(items: Vec<Item>, room: usize) -> Vec<Piece> {
    let mut pieces = Vec::with_capacity(items.len());
    let mut short = Vec::with_capacity(items.len());
    for item in items {
        pieces.push(Piece {
            segs: item.long,
            hit: item.hit,
        });
        short.push(item.short);
    }
    for (at, short) in short.into_iter().enumerate().rev() {
        if total(&pieces) <= room {
            break;
        }
        pieces[at].segs = short;
    }
    pieces
}

/// Those of `pieces` that fit into `room` columns, up to the first that does not. The first of
/// them is cut rather than left out.
pub(super) fn pack(pieces: Vec<Piece>, room: usize) -> Vec<Piece> {
    let mut chosen: Vec<Piece> = Vec::new();
    let mut used = 0;
    for mut piece in pieces {
        let needed = piece.width();
        if chosen.is_empty() {
            if needed > room {
                piece.segs = truncate_segs(&piece.segs, room);
                chosen.push(piece);
                break;
            }
            used = needed;
        } else {
            if used + GAP + needed > room {
                break;
            }
            used += GAP + needed;
        }
        chosen.push(piece);
    }
    chosen
}

fn truncate_segs(segs: &Segs, room: usize) -> Segs {
    let mut out = Vec::new();
    let mut left = room;
    for (text, role) in segs {
        if left == 0 {
            break;
        }
        let needed = width(text);
        if needed > left {
            let cut = truncate(text, left);
            if !cut.is_empty() {
                out.push((cut, *role));
            }
            break;
        }
        out.push((text.clone(), *role));
        left -= needed;
    }
    out
}

#[cfg(test)]
mod tests;
