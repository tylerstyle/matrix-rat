//! The browser's offer to load the page anew, for an update or because the sync keeps failing,
//! and what the line says while an update is under way. The terminal has neither.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::notice::{inner_width, wrap_two_lines};
use super::row::{Row, beside_pill};
use crate::app::{App, UpdateBanner};
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::{HitId, HitMap};

const RELOAD_PILL: &str = " Reload ";
const UPDATE_OFFER: &str = "Update available";
const UPDATE_OFFER_SHORT: &str = "New build";
/// The browser's offer to load the page anew when the sync keeps failing there.
const SYNC_RELOAD: &str = "Sync keeps failing";
const SYNC_RELOAD_SHORT: &str = "Sync stuck";
/// The update waits for what a reload would lose: a send on its way, but also a recovery
/// key being given, a voice message recorded here, a room archive being made.
const UPDATE_AFTER_SEND: &str = "Updating when it is safe…";
const UPDATE_AFTER_SEND_SHORT: &str = "Updating soon…";
const UPDATE_UPDATING: &str = "Updating…";

/// What is said of a new page.
#[derive(Clone, Copy)]
pub(super) struct Update {
    long: &'static str,
    short: &'static str,
    /// With the Reload pill after it.
    reload: bool,
}

pub(super) fn update(app: &App) -> Option<Update> {
    let (long, short, reload) = match app.banner() {
        UpdateBanner::None => return None,
        UpdateBanner::Offer => (UPDATE_OFFER, UPDATE_OFFER_SHORT, true),
        UpdateBanner::SyncReload => (SYNC_RELOAD, SYNC_RELOAD_SHORT, true),
        UpdateBanner::AfterSending => (UPDATE_AFTER_SEND, UPDATE_AFTER_SEND_SHORT, false),
        UpdateBanner::Updating => (UPDATE_UPDATING, UPDATE_UPDATING, false),
    };
    Some(Update {
        long,
        short,
        reload,
    })
}

impl Update {
    /// Whether it is said in full in `room` columns, a blank one before it.
    pub(super) fn fits(self, room: usize) -> bool {
        let pill = if self.reload {
            2 + width(RELOAD_PILL)
        } else {
            0
        };
        1 + width(self.long) + pill <= room
    }

    /// Writes it in full.
    pub(super) fn write(self, row: &mut Row, hits: &mut HitMap) {
        row.write(self.long, Role::Banner);
        if self.reload {
            row.gap(2);
            hits.add(row.write(RELOAD_PILL, Role::Pill), HitId::UpdateReload);
        }
    }

    /// Its rows where it has the whole width of the line to itself.
    pub(super) fn rows(self, line_width: u16, max_rows: u16) -> Vec<String> {
        let full = usize::from(line_width);
        let room = inner_width(full);
        if self.reload {
            let words = beside_pill(" ", (self.long, self.short), RELOAD_PILL, full);
            vec![words.unwrap_or_default()]
        } else if width(self.long) > room && max_rows <= 1 {
            vec![truncate(self.short, room)]
        } else {
            wrap_two_lines(self.long, room, max_rows).0
        }
    }

    /// Draws its [`rows`](Self::rows).
    pub(super) fn draw_rows(self, frame: &mut Frame, app: &mut App, area: Rect, rows: Vec<String>) {
        for (line, y) in rows.into_iter().zip(area.y..area.bottom()) {
            let mut row = Row::new(&app.theme, Rect { y, ..area });
            if !self.reload && area.width >= 3 {
                row.gap(1);
            }
            row.write(line, Role::Banner);
            if self.reload && row.end() + width(RELOAD_PILL) as u16 <= area.right() {
                app.hits
                    .add(row.write(RELOAD_PILL, Role::Pill), HitId::UpdateReload);
            }
            row.draw(frame);
        }
    }

    /// On a phone: what fits of it into the `room` columns that are to be used, or, before the
    /// pill is lost, into all of them. The words, and whether the pill follows.
    pub(super) fn on_phone(
        self,
        room: usize,
        full: usize,
    ) -> Option<(String, Option<&'static str>)> {
        if !self.reload {
            let words = if width(self.long) <= room {
                self.long.to_owned()
            } else {
                truncate(self.short, room)
            };
            return Some((words, None));
        }
        let beside = |room| beside_pill("", (self.long, self.short), RELOAD_PILL, room);
        Some((beside(room).or_else(|| beside(full))?, Some(RELOAD_PILL)))
    }
}
