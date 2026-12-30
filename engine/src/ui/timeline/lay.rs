//! What all messages of a room are laid out with alike (width, theme, pictures, previews,
//! dates), and what comes of it: the rows, and what they want fetched.

use std::collections::BTreeSet;

use ratatui::style::Style;

#[cfg(test)]
use super::flow::Flow;
#[cfg(test)]
use super::message::message_rows;
use super::row::{INDENT, Row};
use crate::config::LinkPreviews;
use crate::dates::Dates;
use crate::images::ImageStore;
use crate::matrix::EmoteCatalog;
use crate::model::Room;
use crate::previews::PreviewStore;
use crate::theme::{Role, Theme};
use crate::ui::jumbo;

/// What decides whether a message gets a link preview under it.
pub struct PreviewView<'a> {
    pub store: &'a PreviewStore,
    pub mode: LinkPreviews,
    /// The room is encrypted, or not known not to be.
    pub encrypted: bool,
    pub ignored: &'a BTreeSet<String>,
}

/// What decides how custom emoji are shown.
pub struct EmoteView<'a> {
    /// The image packs: a reaction with an emoji is named after it where they know it.
    pub catalog: &'a EmoteCatalog,
    /// Nothing is fetched for what these people sent.
    pub ignored: &'a BTreeSet<String>,
}

/// The rows of a room, and the links that would be previewed if they were known.
#[derive(Default)]
pub struct Layout {
    pub rows: Vec<Row>,
    /// Message index and address of the link to ask the homeserver about, for each
    /// message that has one (whether or not its preview is there yet).
    pub wants: Vec<(usize, String)>,
    /// Message index and address of each custom emoji that is shown as a picture once
    /// it is there, in the text or on a reaction.
    pub emote_wants: Vec<(usize, String)>,
}

/// Lays out a room's messages. `revealed` is the message whose spoilers are shown;
/// `images` says how much space each picture gets.
#[cfg(test)]
pub fn build_rows(
    room: &Room,
    max_width: usize,
    theme: &Theme,
    revealed: Option<usize>,
    images: &ImageStore,
) -> Vec<Row> {
    build_layout(
        room,
        max_width,
        theme,
        revealed,
        images,
        None,
        &EmoteView {
            catalog: &EmoteCatalog::default(),
            ignored: &BTreeSet::new(),
        },
    )
    .rows
}

/// [`build_rows`], with link previews when `previews` says so. (The timeline lays its
/// rows out through `memo::lay_out`, which adds notes and read markers to them.)
#[cfg(test)]
pub fn build_layout(
    room: &Room,
    max_width: usize,
    theme: &Theme,
    revealed: Option<usize>,
    images: &ImageStore,
    previews: Option<&PreviewView>,
    emotes: &EmoteView,
) -> Layout {
    lay_all(
        room,
        &Lay::new(max_width, theme, revealed, images, previews, emotes),
    )
}

/// Lays out every message of `room` with `lay`, from scratch.
#[cfg(test)]
pub(super) fn lay_all(room: &Room, lay: &Lay) -> Layout {
    let lay = lay.for_room(room);
    let mut layout = Layout::default();
    let mut flow = Flow::default();
    for (i, message) in room.messages.iter().enumerate() {
        let before = flow.next(&room.messages, i);
        message_rows(i, message, before, &lay, &mut layout);
    }
    layout
}

/// What all messages of a room are laid out with alike.
#[derive(Clone, Copy)]
pub(super) struct Lay<'a> {
    pub(super) max_width: usize,
    /// What is left of it after the indent.
    pub(super) body_width: usize,
    pub(super) theme: &'a Theme,
    /// Foreground only, so the row's selection background shows through.
    pub(super) text_style: Style,
    /// The message whose spoilers are shown.
    pub(super) revealed: Option<usize>,
    /// How much space each picture gets, and which custom emoji pictures are there.
    pub(super) images: &'a ImageStore,
    pub(super) previews: Option<&'a PreviewView<'a>>,
    pub(super) emotes: &'a EmoteView<'a>,
    /// The room continues an older one, as its lineage has it (checked, and never the
    /// room itself): its creation line leads back there.
    pub(super) way_back: bool,
    /// The style of the dates beside the times, and today: the day lines and those dates
    /// are made from them and the day of each message. `None`: the worker's day labels,
    /// and no dates (tests that are not about them).
    pub(super) dates: Option<Dates>,
    /// What can be drawn big here: a message of a few emoji takes more rows then.
    pub(super) big: jumbo::Support,
}

impl<'a> Lay<'a> {
    pub(super) fn new(
        max_width: usize,
        theme: &'a Theme,
        revealed: Option<usize>,
        images: &'a ImageStore,
        previews: Option<&'a PreviewView<'a>>,
        emotes: &'a EmoteView<'a>,
    ) -> Self {
        Self {
            max_width,
            body_width: max_width.saturating_sub(INDENT.len()).max(1),
            theme,
            text_style: Style {
                fg: theme.style(Role::Text).fg,
                ..Style::new()
            },
            revealed,
            images,
            previews,
            emotes,
            way_back: false,
            dates: None,
            big: jumbo::Support::default(),
        }
    }

    /// The same, with messages of a few emoji drawn big where `big` says they can be.
    pub(super) fn with_big(self, big: jumbo::Support) -> Self {
        Self { big, ..self }
    }

    /// The same, with the dates beside the times and the day lines of `dates`.
    pub(super) fn with_dates(self, dates: Dates) -> Self {
        Self {
            dates: Some(dates),
            ..self
        }
    }

    /// The same, for `room`: whether its creation line leads back.
    pub(super) fn for_room(self, room: &Room) -> Self {
        Self {
            way_back: room.lineage.predecessor.is_some(),
            ..self
        }
    }
}
