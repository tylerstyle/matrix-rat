#[cfg(test)]
mod changes;
mod memo;
mod notes;
mod receipts;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::hit::{Button, HitId};
use super::jumbo;
use crate::action::Action;
use crate::action::Pane;
use crate::app::App;
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::config::LinkPreviews;
use crate::dates::Dates;
use crate::highlight::Syntax;
use crate::images::{EMOTE_CELLS, ImageStore, Slot};
use crate::matrix::{EmoteCatalog, is_valid_mxc};
use crate::model::{
    ChangesWaiting, Message, MsgKind, Room, RoomKind, SendState, Shield, ThreadSummary,
};
use crate::previews::{Preview, PreviewStore};
use crate::rich::{self, Format, Rich, Segment};
use crate::text::{line_width, truncate, width, wrap};
use crate::theme::{Role, Theme};

/// One screen row of the timeline.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub struct Row {
    line: Line<'static>,
    /// The message that can be selected through this row; `None` for dividers,
    /// spacing and system lines.
    msg: Option<usize>,
    /// The message this row was produced for, selectable or not. (For the rows of a message
    /// that cannot be selected it is set once they are all laid out.)
    source: usize,
    /// Clickable column ranges inside the row.
    hits: Vec<(u16, u16, HitId)>,
    /// Set if the row is kept free for a picture.
    image: Option<ImageRow>,
    /// Set if the row is kept free for big emoji.
    big: Option<BigRow>,
    /// Cells of the row that custom emoji pictures are painted over.
    emotes: Vec<EmoteSpot>,
    /// What of a voice or audio message the row shows, which looks different while
    /// the message loads or plays (see `ui::audio`).
    audio: Option<AudioPart>,
    /// Where the buttons of its message may be painted on the row (see `notes`).
    free: Free,
}

/// Where on a row the buttons of its message may be painted. Said by what lays the
/// row out, not guessed from what it shows: blanks in a row are no sign of anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Free {
    /// After what the row says, to its end.
    #[default]
    End,
    /// Between what the row says (`text` columns) and what is aligned to its right
    /// end from column `at` on: a code block's "copy", a read marker (see `receipts`).
    Before { text: u16, at: u16 },
    /// Nowhere: the row that names the sender.
    Nowhere,
}

/// A row of a voice or audio message that changes while it loads or plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AudioPart {
    /// Of its first line (`▶ 🎤 note.ogg · 0:12 · 2 kB`), else of its waveform's.
    head: bool,
    /// The first row of that line (a long one takes more).
    first: bool,
    /// Which row of that line, and how many rows it took.
    nth: u16,
    of: u16,
    /// Columns at the row's end that a read marker takes (see `receipts`): it stays.
    marker: u16,
    /// The row starts with the dot of a further message of a run ([`DOT`]): it stays.
    dot: bool,
}

/// Hand-written: the line is what the message says, and who sent it.
impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Row")
            .field("width", &line_width(&self.line))
            .field("msg", &self.msg)
            .field("source", &self.source)
            .field("hits", &self.hits)
            .field("image", &self.image)
            .field("big", &self.big)
            .field("emotes", &self.emotes.len())
            .field("audio", &self.audio)
            .field("free", &self.free)
            .finish_non_exhaustive()
    }
}

/// The two cells of a row that a custom emoji's picture goes over.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
struct EmoteSpot {
    /// Column of the first cell, from the row's left edge.
    col: u16,
    /// The picture's `mxc://` address.
    url: String,
}

/// Hand-written: the address stays out of logs.
impl std::fmt::Debug for EmoteSpot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmoteSpot")
            .field("col", &self.col)
            .finish_non_exhaustive()
    }
}

/// One row of the space a picture takes.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
struct ImageRow {
    /// Which row of the picture, from its top.
    row: u16,
    /// Size of the whole picture in cells.
    cols: u16,
    rows: u16,
}

/// One row of the space the emoji of a message drawn big take (see [`super::jumbo`]).
#[derive(Debug, Clone)]
#[cfg_attr(test, derive(PartialEq))]
struct BigRow {
    /// Which row of the block, from its top.
    row: u16,
    block: Arc<jumbo::Block>,
}

impl Row {
    fn plain(line: Line<'static>, msg: Option<usize>) -> Self {
        Self {
            line,
            msg,
            source: msg.unwrap_or(0),
            hits: Vec::new(),
            image: None,
            big: None,
            emotes: Vec::new(),
            audio: None,
            free: Free::End,
        }
    }

    /// Makes the row one of the message at `to`: the row's message is at another place
    /// among the room's now (see `memo`).
    fn renumber(&mut self, to: usize) {
        if self.msg.is_some() {
            self.msg = Some(to);
        }
        self.source = to;
        for hit in &mut self.hits {
            hit.2 = renumber_hit(hit.2, to);
        }
    }
}

const INDENT: &str = "  ";

/// What the first line of a further message of a run of one sender's messages starts
/// with in place of [`INDENT`]: a dot under the header's `●`, so that messages in a row
/// are told apart without a row more. The dot says it, colour only mutes it: it is
/// there without colours (`NO_COLOR`) too. As wide as the indent, so nothing moves.
const DOT: &str = "· ";

/// Puts the dot ([`DOT`]) in place of the indent `line` starts with, in the colour of
/// a header's time. A line that does not start with the plain indent is left as it is.
/// Whether it did.
fn put_dot(line: &mut Line<'static>, theme: &Theme) -> bool {
    match line.spans.first_mut() {
        Some(first) if first.content == INDENT && first.style == Style::new() => {
            // Foreground only, so the row's selection background shows through.
            let muted = Style {
                fg: theme.style(Role::Timestamp).fg,
                ..Style::new()
            };
            *first = Span::styled(DOT, muted);
            true
        }
        _ => false,
    }
}

/// Whether a reaction is made with a custom emoji: its key is an `mxc://` address.
fn is_mxc_key(key: &str) -> bool {
    key.trim_start()
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mxc://"))
}

/// What a reaction chip shows without a picture. A custom emoji shows by its shortcode
/// where the packs know it, and never by its address.
fn reaction_label(key: &str, emotes: &EmoteCatalog) -> String {
    if !is_mxc_key(key) {
        return key.to_owned();
    }
    match emotes.shortcode_for_url(key.trim()) {
        Some(code) => format!(":{code}:"),
        None => rich::EMOTICON_PLACEHOLDER.to_owned(),
    }
}

/// How a reaction chip of ours that could not be sent ends: ✕ after its count.
const FAILED_CHIP: &str = " ✕ ";

/// The label that copies a code block, at the right end of its first line.
const COPY_LABEL: &str = "copy";

/// Warning sign placed next to a sender's name for an unrecognised sender mismatch.
/// Plain U+26A0 without VS16 so its display width is 1 cell across terminals and web.
const MISMATCH_MARK: &str = "\u{26a0}";

/// What is shown after a message's text, each part in its own role: "(edited)" and
/// the other badges, "sending" or "not sent", and a change of ours to it that could not
/// be sent. Empty for nothing.
/// `repeated_shield`: the message before it, from the same sender, carries the same
/// shield, which is then not said again. [`Shield::SenderMismatch`] is omitted here
/// because its warning sign is shown next to the sender's name instead.
fn marker(message: &Message, repeated_shield: bool) -> Vec<(String, Role)> {
    let shield = message
        .shield
        .filter(|shield| !repeated_shield && *shield != Shield::SenderMismatch);
    let mut parts = Vec::new();
    match (message.state, message.edited, message.pinned) {
        // Behind something in the room that could not be sent: it goes once that is
        // tried again or discarded.
        (SendState::Sending, _, _) if message.held => {
            parts.push(("◌ waiting".to_owned(), Role::Muted));
        }
        (SendState::Sending, _, _) => parts.push((message.sending_label(), Role::Muted)),
        (SendState::Failed, _, _) => parts.push((message.failed_label(), Role::Error)),
        (SendState::Sent, edited, pinned) => {
            let role = match shield {
                Some(shield) if shield.serious() => Role::Error,
                Some(_) => Role::Muted,
                None if pinned => Role::StatusKey,
                None => Role::Muted,
            };
            let badges: Vec<&str> = shield
                .map(|shield| shield.label())
                .into_iter()
                .chain(pinned.then_some("(pinned)"))
                .chain(message.saved.then_some("(saved)"))
                .chain(edited.then_some("(edited)"))
                .collect();
            if !badges.is_empty() {
                parts.push((badges.join(" "), role));
            }
        }
    }
    let not_sent = |what: &str, why: &str| {
        if why.is_empty() {
            format!("✕ {what} not sent")
        } else {
            format!("✕ {what} not sent: {why}")
        }
    };
    if let Some(why) = &message.edit_error {
        parts.push((not_sent("edit", why), Role::Error));
    }
    if let Some(why) = &message.delete_error {
        parts.push((not_sent("deletion", why), Role::Error));
    }
    if let Some(why) = &message.reaction_error {
        parts.push((not_sent("reaction", why), Role::Error));
    }
    let waiting = message.waits.labels();
    parts.extend(waiting.map(|label| (label.to_owned(), Role::Muted)));
    parts
}

/// How wide the parts of a marker are, joined by spaces.
fn marker_width(parts: &[(String, Role)]) -> usize {
    parts.iter().map(|(part, _)| width(part)).sum::<usize>() + parts.len().saturating_sub(1)
}

/// The parts of a marker after what a row holds, each after a space.
fn push_marker(
    spans: &mut Vec<Span<'static>>,
    parts: Vec<(String, Role)>,
    style: impl Fn(Role) -> Style,
) {
    for (part, role) in parts {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(part, style(role)));
    }
}

/// The parts of a marker on rows of their own, joined by spaces.
///
/// When any part carries [`Role::Error`] (e.g. `"✕ not sent: …"` or a failed edit/delete
/// reason), the marker wraps onto further rows at `body_width` so the full failure reason
/// stays readable on narrow screens. So it does when a change of ours waits. Other badges stay
/// on one truncated row.
fn marker_lines(
    parts: Vec<(String, Role)>,
    body_width: usize,
    style: impl Fn(Role) -> Style,
) -> Vec<Line<'static>> {
    let to_be_read =
        |(part, role): &(String, Role)| *role == Role::Error || ChangesWaiting::is_label(part);
    if !parts.iter().any(to_be_read) {
        let mut own = vec![Span::raw(INDENT)];
        let mut left = body_width;
        for (n, (part, role)) in parts.into_iter().enumerate() {
            if n > 0 && left > 1 {
                own.push(Span::raw(" "));
                left -= 1;
            }
            let part = truncate(&part, left);
            left -= width(&part);
            own.push(Span::styled(part, style(role)));
        }
        return vec![Line::from(own)];
    }

    let max_w = body_width.max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = vec![Span::raw(INDENT)];
    let mut used = 0usize;

    for (part, role) in parts {
        let part_w = width(&part);
        let sep = usize::from(used > 0);
        if used + sep + part_w <= max_w {
            if used > 0 {
                current.push(Span::raw(" "));
                used += 1;
            }
            current.push(Span::styled(part, style(role)));
            used += part_w;
        } else if part_w <= max_w {
            if used > 0 {
                lines.push(Line::from(std::mem::replace(
                    &mut current,
                    vec![Span::raw(INDENT)],
                )));
            }
            current.push(Span::styled(part, style(role)));
            used = part_w;
        } else {
            if used > 0 {
                lines.push(Line::from(std::mem::replace(
                    &mut current,
                    vec![Span::raw(INDENT)],
                )));
                used = 0;
            }
            let wrapped = wrap(&part, max_w);
            let last_idx = wrapped.len().saturating_sub(1);
            for (idx, chunk) in wrapped.into_iter().enumerate() {
                let chunk_w = width(&chunk);
                current.push(Span::styled(chunk, style(role)));
                if idx < last_idx {
                    lines.push(Line::from(std::mem::replace(
                        &mut current,
                        vec![Span::raw(INDENT)],
                    )));
                    used = 0;
                } else {
                    used = chunk_w;
                }
            }
        }
    }
    if used > 0 || lines.is_empty() {
        lines.push(Line::from(current));
    }
    lines
}

/// Columns the line of a deleted message keeps beside its marker at least (as wide as
/// "Message deleted"); with fewer the marker goes on a row of its own.
const DELETED_KEEPS: usize = 15;

/// The rows of a deleted message: who deleted it and why, in one row cut to the width,
/// with its marker after it. The reason and the name are someone else's text: drawn as
/// one plain span, never as Markdown, with no links and no colours of code. A long
/// reason is cut to leave room for the marker; where too little would be left of the
/// line, the marker gets a row of its own.
fn deleted_rows(i: usize, message: &Message, repeated_shield: bool, lay: &Lay) -> Vec<Row> {
    let Lay {
        body_width, theme, ..
    } = *lay;
    let line = message.deleted_line();
    // What goes after the line, each part in its own role, joined by spaces.
    let parts = marker(message, repeated_shield);
    let after = parts.iter().map(|(part, _)| width(part) + 1).sum::<usize>();
    let room = body_width.saturating_sub(after);
    // Both fit: the marker, and as much of the line as it keeps (an empty line keeps
    // nothing, and its marker may still be wider than the body).
    let beside = after == 0 || body_width >= after + DELETED_KEEPS.min(width(&line));
    let mut spans = vec![
        Span::raw(INDENT),
        Span::styled(
            truncate(&line, if beside { room } else { body_width }),
            theme.style(Role::ReplyQuote),
        ),
    ];
    let mut rows = Vec::new();
    if beside {
        push_marker(&mut spans, parts, |role| theme.style(role));
        rows.push(Row::plain(Line::from(spans), Some(i)));
    } else {
        rows.push(Row::plain(Line::from(spans), Some(i)));
        for line in marker_lines(parts, body_width, |role| theme.style(role)) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
    rows
}

/// The rows of a message drawn big: blank, as wide as the emoji of `block`, which are
/// drawn over them at the end of the frame (see [`jumbo`]). What is shown after a
/// message's text goes beside the last one, or on rows of its own.
fn big_rows(i: usize, block: jumbo::Block, parts: Vec<(String, Role)>, lay: &Lay) -> Vec<Row> {
    let Lay {
        max_width,
        body_width,
        theme,
        ..
    } = *lay;
    let block = Arc::new(block);
    let cols = usize::from(block.cols());
    let mut rows: Vec<Row> = (0..block.rows())
        .map(|row| Row {
            big: Some(BigRow {
                row,
                block: Arc::clone(&block),
            }),
            ..Row::plain(
                Line::from(vec![Span::raw(INDENT), Span::raw(" ".repeat(cols))]),
                Some(i),
            )
        })
        .collect();
    if parts.is_empty() {
        return rows;
    }
    if INDENT.len() + cols + 1 + marker_width(&parts) <= max_width
        && let Some(last) = rows.last_mut()
    {
        push_marker(&mut last.line.spans, parts, |role| theme.style(role));
    } else {
        for line in marker_lines(parts, body_width, |role| theme.style(role)) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
    rows
}

/// What a row of the sound's message shows while it loads or plays, in `width`
/// columns (`full`: those of a row without a read marker); `None` where the row stays
/// as it is. A name too long for the first row goes on over the rows the first line
/// took; a waveform that took more than one row says all in its first, the others are
/// left empty.
fn sound_row(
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
            let at = super::audio::HeadRow {
                nth: usize::from(part.nth),
                of: usize::from(part.of),
                full,
            };
            let head = super::audio::head_row(view, file, INDENT, width, spinner, speed, theme, at);
            Some((head.line, head.speed_cols))
        }
        (false, true) => {
            super::audio::wave(view, waveform, INDENT, width, theme).map(|line| (line, None))
        }
        (false, false) => super::audio::wave(view, waveform, INDENT, width, theme)
            .map(|_| (Line::default(), None)),
    };
    if part.dot
        && let Some((line, _)) = &mut out
    {
        put_dot(line, theme);
    }
    out
}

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

/// Whether the custom emoji in the text of `message` may be shown as pictures: the
/// terminal can draw them, and the message is an ordinary one from someone who is not
/// ignored (a deleted one, or one that could not be decrypted, shows nothing of them).
fn emote_pictures(message: &Message, images: &ImageStore, ignored: &BTreeSet<String>) -> bool {
    images.emote_pictures()
        && matches!(
            message.kind,
            MsgKind::Text | MsgKind::Emote | MsgKind::Notice
        )
        && !message
            .sender_id
            .as_deref()
            .is_some_and(|id| ignored.contains(id))
}

/// The address that gets a preview under `message`: its first link, when previews are on
/// for this room and the message is an ordinary, sent text from someone who is not
/// ignored (a redacted message, one that could not be decrypted, a picture or a file has
/// none), and the address is one the server is asked about.
fn preview_url<'r>(message: &Message, rich: &'r Rich, view: &PreviewView) -> Option<&'r str> {
    if !view.mode.allows(view.encrypted)
        || !matches!(
            message.kind,
            MsgKind::Text | MsgKind::Emote | MsgKind::Notice
        )
        || message.state != SendState::Sent
        || message.image.is_some()
        || message.file.is_some()
        || message
            .sender_id
            .as_deref()
            .is_some_and(|id| view.ignored.contains(id))
    {
        return None;
    }
    let url = rich.links.first()?;
    crate::previews::eligible(url).then_some(url.as_str())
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

/// The rows under a message for its link's preview: the title in bold, and up to two
/// lines of description. Plain text only: it is from whoever wrote the page.
fn preview_rows(preview: &Preview, msg: usize, body_width: usize, theme: &Theme) -> Vec<Row> {
    const BAR: &str = "│ ";
    let room = body_width.saturating_sub(width(BAR)).max(1);
    let row = |text: String, style: Style| {
        Row::plain(
            Line::from(vec![
                Span::raw(INDENT),
                Span::styled(BAR, theme.style(Role::Muted)),
                Span::styled(text, style),
            ]),
            Some(msg),
        )
    };
    let title = Style {
        fg: theme.style(Role::Text).fg,
        ..Style::new()
    }
    .add_modifier(Modifier::BOLD);
    let mut rows = vec![row(truncate(&preview.title, room), title)];
    let mut lines = wrap(&preview.description, room);
    let more = lines.len() > 2;
    lines.truncate(2);
    if more && let Some(last) = lines.last_mut() {
        *last = truncate(&format!("{last}…"), room);
    }
    for line in lines.into_iter().filter(|line| !line.is_empty()) {
        rows.push(row(line, theme.style(Role::Muted)));
    }
    rows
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
fn lay_all(room: &Room, lay: &Lay) -> Layout {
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
struct Lay<'a> {
    max_width: usize,
    /// What is left of it after the indent.
    body_width: usize,
    theme: &'a Theme,
    /// Foreground only, so the row's selection background shows through.
    text_style: Style,
    /// The message whose spoilers are shown.
    revealed: Option<usize>,
    /// How much space each picture gets, and which custom emoji pictures are there.
    images: &'a ImageStore,
    previews: Option<&'a PreviewView<'a>>,
    emotes: &'a EmoteView<'a>,
    /// The room continues an older one, as its lineage has it (checked, and never the
    /// room itself): its creation line leads back there.
    way_back: bool,
    /// The style of the dates beside the times, and today: the day lines and those dates
    /// are made from them and the day of each message. `None`: the worker's day labels,
    /// and no dates (tests that are not about them).
    dates: Option<Dates>,
    /// What can be drawn big here: a message of a few emoji takes more rows then.
    big: jumbo::Support,
}

impl<'a> Lay<'a> {
    fn new(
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
    fn with_big(self, big: jumbo::Support) -> Self {
        Self { big, ..self }
    }

    /// The same, with the dates beside the times and the day lines of `dates`.
    fn with_dates(self, dates: Dates) -> Self {
        Self {
            dates: Some(dates),
            ..self
        }
    }

    /// The same, for `room`: whether its creation line leads back.
    fn for_room(self, room: &Room) -> Self {
        Self {
            way_back: room.lineage.predecessor.is_some(),
            ..self
        }
    }
}

/// What the rows of a message take from the messages before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Before {
    /// A day divider goes first: the message before was on another day.
    day: bool,
    /// The sender's name and the time go first.
    header: bool,
    /// An empty row goes first.
    gap: bool,
    /// A further message of a run of one sender's messages, under the header of the
    /// first: its first line starts with a dot ([`DOT`]) to tell it from the one before.
    further: bool,
    /// The message before it, from the same sender, carries the same shield.
    repeated_shield: bool,
}

/// What tells the day of a message from another's: its date; for one without (the
/// demo's) its day in words. Not the worker's words for a message that has a date:
/// made on the worker's day, they stay as they were after midnight until the room
/// changes again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Day<'a> {
    Date(jiff::civil::Date),
    Words(&'a str),
}

impl<'a> Day<'a> {
    fn of(message: &'a Message) -> Self {
        message.date.map_or(Self::Words(&message.day), Self::Date)
    }
}

/// What the rows so far showed, to decide on day dividers, sender headers and the dots
/// of further messages of a run.
#[derive(Default)]
struct Flow<'a> {
    last_day: Option<Day<'a>>,
    /// The last message of the sender whose header is the last one, while what follows
    /// is theirs. Senders are told apart by their user IDs: two people may go by the
    /// same name (see `Message::same_sender`).
    last_sender: Option<&'a Message>,
}

impl<'a> Flow<'a> {
    /// What the message at `i` takes from the messages before it; the flow moves past it.
    fn next(&mut self, messages: &'a [Message], i: usize) -> Before {
        let message = &messages[i];
        match message.kind {
            // A line of its own: whoever speaks next gets a header again.
            MsgKind::ReadMarker | MsgKind::System => {
                self.last_sender = None;
                return Before::default();
            }
            MsgKind::Text
            | MsgKind::Emote
            | MsgKind::Notice
            | MsgKind::Redacted
            | MsgKind::Undecryptable => {}
        }
        let repeated_shield = i > 0 && message.shield.is_some() && {
            let before = &messages[i - 1];
            before.shield == message.shield
                && before.same_sender(message)
                && Day::of(before) == Day::of(message)
        };
        let day = self.last_day != Some(Day::of(message));
        let is_emote = message.kind == MsgKind::Emote;
        let same = self.last_sender.is_some_and(|last| {
            last.same_sender(message)
                && (last.kind == MsgKind::Notice) == (message.kind == MsgKind::Notice)
                && (last.shield == Some(Shield::SenderMismatch))
                    == (message.shield == Some(Shield::SenderMismatch))
        });
        let header = !is_emote && (day || !same);
        let gap = !day && (header || (is_emote && self.last_sender.is_some()));
        // An action line names its sender itself, and never goes on a run: no dot.
        let further = !is_emote && !header;
        self.last_day = Some(Day::of(message));
        // An action line stands alone: whoever speaks next gets a header again.
        self.last_sender = (!is_emote).then_some(message);
        Before {
            day,
            header,
            gap,
            further,
            repeated_shield,
        }
    }
}

/// Lays out the message at `i` of its room: adds its rows to `out`, and the links and
/// custom emoji it wants fetched. `before`: what it takes from the messages before it.
/// Whether the colouring of its code was cut short for lack of time: laid out again, it
/// may get more colours (see [`crate::highlight::colour`]).
fn message_rows(i: usize, message: &Message, before: Before, lay: &Lay, out: &mut Layout) -> bool {
    let Lay {
        max_width,
        body_width,
        theme,
        text_style,
        revealed,
        images,
        previews,
        emotes,
        way_back,
        dates,
        big,
    } = *lay;
    let Layout {
        rows,
        wants,
        emote_wants,
    } = out;
    let start = rows.len();
    let repeated_shield = before.repeated_shield;
    let mut cut_short = false;
    'message: {
        match message.kind {
            MsgKind::ReadMarker => {
                let label = " new ";
                let fill = max_width.saturating_sub(width(label));
                let left = fill / 2;
                rows.push(Row::plain(
                    Line::from(Span::styled(
                        format!("{}{label}{}", "─".repeat(left), "─".repeat(fill - left)),
                        theme.style(Role::BorderFocused),
                    )),
                    None,
                ));
                break 'message;
            }
            MsgKind::System => {
                for text in wrap(&format!("· {}", message.body), body_width) {
                    rows.push(Row::plain(
                        Line::from(vec![
                            Span::raw(INDENT),
                            Span::styled(text, theme.style(Role::Muted)),
                        ]),
                        None,
                    ));
                }
                // The room continues an older one: the way back, at the top of it. Only
                // where the room's lineage names that room too: it knows the room's own
                // id, and a creation naming its own room leads nowhere.
                if message.continues && way_back {
                    let link = truncate("↖ Go to the old room", body_width);
                    let start = width(INDENT) as u16;
                    let cols = width(&link) as u16;
                    rows.push(Row {
                        hits: vec![(start, start + cols, HitId::Do(Action::GoToOldRoom))],
                        ..Row::plain(
                            Line::from(vec![
                                Span::raw(INDENT),
                                Span::styled(link, theme.style(Role::Link)),
                            ]),
                            None,
                        )
                    });
                }
                break 'message;
            }
            MsgKind::Text
            | MsgKind::Emote
            | MsgKind::Notice
            | MsgKind::Redacted
            | MsgKind::Undecryptable => {}
        }

        if before.day {
            // Made here, as it is today: the worker's label may be of the day before.
            let day = match dates.zip(message.date) {
                Some((dates, date)) => dates.day_line(date),
                None => message.day.clone(),
            };
            let label = truncate(&format!(" {day} "), max_width);
            let fill = max_width.saturating_sub(width(&label));
            let left = fill / 2;
            rows.push(Row::plain(
                Line::from(Span::styled(
                    format!("{}{label}{}", "─".repeat(left), "─".repeat(fill - left)),
                    theme.style(Role::DateDivider),
                )),
                None,
            ));
        } else if before.gap {
            rows.push(Row::plain(Line::default(), None));
        }

        if before.header {
            // The colour of the user ID, as the name may change or be someone else's too.
            let color = Style::new().fg(theme.user_color(message.sender_key()));
            let mut spans = vec![Span::styled("● ", color)];
            let sender = message.sender_name();
            let mismatch = message.shield == Some(Shield::SenderMismatch);
            let is_notice = message.kind == MsgKind::Notice;
            // " ⚠" sits right next to the sender's name; reserve its 2 cells so narrow
            // panes drop the timestamp and shorten the name rather than clip the warning.
            let warn_w = if mismatch { 2 } else { 0 };
            let notice_mark = " · notice";
            let notice_w = if is_notice { width(notice_mark) } else { 0 };
            let show_notice = is_notice && 2 + warn_w + notice_w < max_width;
            let reserved_notice = if show_notice { notice_w } else { 0 };
            // The time, with the date of a message from an earlier day where it fits; the
            // date goes first where the row is narrow, then the time.
            let fits = |stamp: &str| {
                2 + width(&sender) + warn_w + 2 + width(stamp) + reserved_notice <= max_width
            };
            let date = dates
                .zip(message.date)
                .and_then(|(dates, date)| dates.beside_time(date));
            // A message without a time (none that the worker makes) gets its date
            // alone, and with neither no gap after the name.
            let stamp = date
                .map(|date| match message.time.as_str() {
                    "" => date,
                    time => format!("{time} - {date}"),
                })
                .filter(|stamp| fits(stamp))
                .or_else(|| fits(&message.time).then(|| message.time.clone()))
                .filter(|stamp| !stamp.is_empty());
            // A name told apart by its ID keeps the ID (see `fit_name`).
            let name = crate::model::fit_name(
                &sender,
                max_width.saturating_sub(2 + warn_w + reserved_notice),
            );
            let name_w = width(&name);
            let hit_w = (2 + name_w).min(max_width) as u16;
            spans.push(Span::styled(name, color.add_modifier(Modifier::BOLD)));
            if mismatch {
                if 2 + name_w + 2 <= max_width {
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(MISMATCH_MARK, theme.style(Role::Error)));
                } else if 2 + name_w < max_width {
                    spans.push(Span::styled(MISMATCH_MARK, theme.style(Role::Error)));
                }
            }
            if let Some(stamp) = stamp {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(stamp, theme.style(Role::Timestamp)));
            }
            if show_notice {
                spans.push(Span::styled(notice_mark, theme.style(Role::ReplyQuote)));
            }
            let mut row = Row::plain(Line::from(spans), Some(i));
            if message.sender_id.is_some() && hit_w > 0 {
                row.hits.push((0, hit_w, HitId::Sender(i)));
            }
            // The buttons go with what the message says, not with who said it.
            row.free = Free::Nowhere;
            rows.push(row);
        }
        // The message's own first line, whatever it shows: the quote it replies to, a
        // picture's top row, the text, a poll's question.
        let first_line = rows.len();

        if let Some((sender, quoted)) = &message.reply_to {
            let quoted = quoted.replace('\n', " ");
            let quote = if sender.is_empty() {
                format!("┃ {quoted}")
            } else {
                format!("┃ {sender}: {quoted}")
            };
            let shown = truncate(&quote, body_width);
            let start = INDENT.len() as u16;
            let hits = if message.reply_event.is_some() {
                vec![(start, start + width(&shown) as u16, HitId::ReplyQuote(i))]
            } else {
                Vec::new()
            };
            rows.push(Row {
                hits,
                ..Row::plain(
                    Line::from(vec![
                        Span::raw(INDENT),
                        Span::styled(shown, theme.style(Role::ReplyQuote)),
                    ]),
                    Some(i),
                )
            });
        }

        if message.kind == MsgKind::Redacted {
            rows.extend(deleted_rows(i, message, repeated_shield, lay));
        } else if let Some(poll) = &message.poll {
            push_poll_rows(
                rows,
                i,
                message,
                poll,
                body_width,
                max_width,
                theme,
                text_style,
                repeated_shield,
            );
        } else {
            // A picture: rows are kept free here and painted over when drawn. Its
            // caption follows as the text; without pictures the text names the file.
            let mut body_text = message.body.as_str();
            let mut text_wanted = true;
            if let Some(image) = &message.image {
                let slot = images.slot(image, body_width);
                let start = INDENT.len() as u16;
                match &slot {
                    Slot::Cells(cols, count) => {
                        for row in 0..*count {
                            rows.push(Row {
                                hits: vec![(start, start + cols, HitId::Image(i))],
                                image: Some(ImageRow {
                                    row,
                                    cols: *cols,
                                    rows: *count,
                                }),
                                ..Row::plain(Line::from(Span::raw(INDENT)), Some(i))
                            });
                        }
                    }
                    Slot::Failed(reason) if message.file.is_none() => {
                        let text = truncate(&format!("🖼  {} — {reason}", image.name), body_width);
                        let end = start + width(&text) as u16;
                        rows.push(Row {
                            // Clicking tries again, through the viewer.
                            hits: vec![(start, end, HitId::Image(i))],
                            ..Row::plain(
                                Line::from(vec![
                                    Span::raw(INDENT),
                                    Span::styled(text, theme.style(Role::Muted)),
                                ]),
                                Some(i),
                            )
                        });
                    }
                    Slot::Failed(_) | Slot::Off => {}
                }
                if slot != Slot::Off && message.file.is_none() {
                    body_text = image.caption.as_deref().unwrap_or("");
                    text_wanted = !body_text.is_empty();
                }
            }

            let playable = message.is_playable() && message.state != SendState::Failed;
            let emote_mismatch =
                message.kind == MsgKind::Emote && message.shield == Some(Shield::SenderMismatch);
            let (body_style, intro) = match message.kind {
                MsgKind::Emote => (
                    Style::new().fg(theme.user_color(message.sender_key())),
                    Some(format!("* {} ", message.sender_name())),
                ),
                MsgKind::Notice => (theme.style(Role::Muted), None),
                MsgKind::Undecryptable => (theme.style(Role::ReplyQuote), None),
                // System lines, the read marker and deleted messages are drawn above.
                MsgKind::Text | MsgKind::System | MsgKind::ReadMarker | MsgKind::Redacted => {
                    (text_style, None)
                }
            };
            let mut rich = Rich::of(message.html.as_deref(), body_text);
            cut_short = crate::highlight::colour(&mut rich);
            if let (Some(intro), Some(first)) = (intro, rich.lines.first_mut()) {
                first.segments.insert(
                    0,
                    Segment {
                        text: intro,
                        format: Format::default(),
                    },
                );
            }
            if emote_mismatch && let Some(first) = rich.lines.first_mut() {
                first.segments.insert(
                    0,
                    Segment {
                        text: format!("{MISMATCH_MARK} "),
                        format: Format::default(),
                    },
                );
            }
            if playable && let Some(first) = rich.lines.first_mut() {
                first.segments.insert(
                    0,
                    Segment {
                        text: "▶ ".to_owned(),
                        format: Format::default(),
                    },
                );
            }
            let reveal = revealed == Some(i);
            // Custom emoji get two cells for their picture where it is there to draw;
            // one under a spoiler only while the message is uncovered.
            if emote_pictures(message, images, emotes.ignored) {
                let mut hidden = vec![false; rich.emotes.len()];
                for segment in rich.all_segments() {
                    if let Some(e) = segment.format.emote
                        && segment.format.spoiler
                        && !reveal
                        && let Some(hidden) = hidden.get_mut(e)
                    {
                        *hidden = true;
                    }
                }
                for (emote, hidden) in rich.emotes.iter_mut().zip(hidden) {
                    if !hidden {
                        emote.picture = images.emote_ready(&emote.url);
                        emote_wants.push((i, emote.url.clone()));
                    }
                }
            }
            let mut wrapped = if let Some(block) = jumbo::Block::of(message, &rich, big, body_width)
            {
                rows.extend(big_rows(i, block, marker(message, repeated_shield), lay));
                Vec::new()
            } else if text_wanted {
                rich::wrap(&rich, body_width)
            } else {
                // A picture without a caption; a marker still gets its row.
                let parts = marker(message, repeated_shield);
                if !parts.is_empty() {
                    for line in marker_lines(parts, body_width, |role| theme.style(role)) {
                        rows.push(Row::plain(line, Some(i)));
                    }
                }
                Vec::new()
            };
            let last = wrapped.len().saturating_sub(1);
            // A voice or audio message: its first line and its waveform change
            // while it loads or plays (they are drawn over, see `draw`).
            let sound = sound_rows(message, &rich);
            let head_rows = wrapped.iter().filter(|row| row.line == 0).count() as u16;
            let mut wave_seen = false;
            let play_style = Style {
                fg: theme.style(Role::Link).fg,
                ..Style::new()
            }
            .add_modifier(Modifier::BOLD);
            // The block the previous row belonged to, to find the first row of each.
            let mut in_block = None;
            for (n, row) in wrapped.drain(..).enumerate() {
                let first_of = row
                    .block
                    .filter(|b| in_block != Some(*b))
                    .filter(|b| rich.code_blocks.get(*b).is_some_and(|c| !c.text.is_empty()));
                in_block = row.block;
                let audio = sound.and_then(|waveform| match row.line {
                    0 => Some(AudioPart {
                        head: true,
                        first: n == 0,
                        nth: n as u16,
                        of: head_rows,
                        marker: 0,
                        // Set with the dot (see below).
                        dot: false,
                    }),
                    1 if waveform => Some(AudioPart {
                        head: false,
                        first: !std::mem::replace(&mut wave_seen, true),
                        nth: 0,
                        of: 1,
                        marker: 0,
                        dot: false,
                    }),
                    _ => None,
                });
                let mut spans = vec![Span::raw(INDENT)];
                let mut segment_hits = Vec::new();
                let mut spots = Vec::new();
                let mut col = INDENT.len();
                let play_start = col as u16;
                if !row.prefix.is_empty() {
                    col += width(&row.prefix);
                    spans.push(Span::styled(row.prefix, theme.style(Role::Muted)));
                }
                for (seg_idx, segment) in row.segments.into_iter().enumerate() {
                    let segment_width = width(&segment.text);
                    if let Some(emote) = segment.emote_box().and_then(|e| rich.emotes.get(e)) {
                        spots.push(EmoteSpot {
                            col: col as u16,
                            url: emote.url.clone(),
                        });
                    }
                    let (text, style) = styled(&segment, body_style, theme, reveal);
                    if let Some(link) = segment.format.link {
                        segment_hits.push((
                            col as u16,
                            (col + segment_width) as u16,
                            HitId::Link(i, link),
                        ));
                    }
                    col += segment_width;
                    if n == 0
                        && seg_idx == 0
                        && playable
                        && let Some(rest) = text.strip_prefix("▶ ")
                    {
                        spans.push(Span::styled("▶ ", play_style));
                        if !rest.is_empty() {
                            spans.push(Span::styled(rest.to_owned(), style));
                        }
                    } else if n == 0
                        && seg_idx == 0
                        && emote_mismatch
                        && let Some(rest) = text.strip_prefix(MISMATCH_MARK)
                    {
                        spans.push(Span::styled(MISMATCH_MARK, theme.style(Role::Error)));
                        if !rest.is_empty() {
                            spans.push(Span::styled(rest.to_owned(), style));
                        }
                    } else {
                        spans.push(Span::styled(text, style));
                    }
                }
                let mut hits = Vec::new();
                if n == 0 && playable && (col as u16) > play_start {
                    hits.push((play_start, col as u16, HitId::PlayMedia(i)));
                }
                hits.extend(segment_hits);
                // "(edited)", "sending" and "not sent" go after the text, or on rows of
                // their own when there is no room left.
                let mut own_rows = Vec::new();
                let parts = if n == last {
                    marker(message, repeated_shield)
                } else {
                    Vec::new()
                };
                if !parts.is_empty() {
                    let label_width = marker_width(&parts);
                    if col + 1 + label_width <= max_width {
                        col += 1 + label_width;
                        push_marker(&mut spans, parts, |role| theme.style(role));
                    } else {
                        own_rows = marker_lines(parts, body_width, |role| theme.style(role))
                            .into_iter()
                            .map(|line| Row::plain(line, Some(i)))
                            .collect();
                    }
                }
                // "copy" at the right end of a code block's first line, where it fits.
                let mut free = Free::End;
                if let Some(block) = first_of {
                    let label_width = width(COPY_LABEL);
                    if col + 1 + label_width <= max_width {
                        let start = max_width - label_width;
                        spans.push(Span::raw(" ".repeat(start - col)));
                        spans.push(Span::styled(COPY_LABEL, theme.style(Role::Muted)));
                        hits.push((
                            start as u16,
                            (start + label_width) as u16,
                            HitId::CopyCode(i, block),
                        ));
                        free = Free::Before {
                            text: col as u16,
                            at: start as u16,
                        };
                    }
                }
                rows.push(Row {
                    hits,
                    emotes: spots,
                    audio,
                    free,
                    ..Row::plain(Line::from(spans), Some(i))
                });
                rows.extend(own_rows);
            }

            // The first link's preview, under the text.
            if let Some(view) = previews
                && let Some(url) = preview_url(message, &rich, view)
            {
                wants.push((i, url.to_owned()));
                if let Some(preview) = view.store.get(url) {
                    rows.extend(preview_rows(preview, i, body_width, theme));
                }
            }
        }

        // Reaction chips, wrapped onto further rows when they do not fit. One made
        // with a custom emoji shows its picture once it is there.
        let mut spans = vec![Span::raw(INDENT)];
        let mut hits = Vec::new();
        let mut spots = Vec::new();
        let mut col = INDENT.len();
        // Reactions stay on a message that could not be decrypted (they are not
        // encrypted), but like its text they show nothing of their pictures.
        let chip_pictures = images.emote_pictures()
            && !matches!(message.kind, MsgKind::Redacted | MsgKind::Undecryptable)
            && !message
                .sender_id
                .as_deref()
                .is_some_and(|id| emotes.ignored.contains(id));
        for (r, reaction) in message.reactions.iter().enumerate() {
            let key = reaction.key.trim();
            let wanted = chip_pictures && is_mxc_key(key) && is_valid_mxc(key);
            if wanted {
                emote_wants.push((i, key.to_owned()));
            }
            // A chip too wide for the pane is cut short, and then has no room for
            // the picture: it shows the name instead, as much of it as fits.
            // One of ours that could not be sent says so after its count.
            let failed = if reaction.failed { FAILED_CHIP } else { " " };
            let pictured = format!(" {} {}{failed}", rich::EMOTE_BOX, reaction.count);
            let picture = wanted && images.emote_ready(key) && width(&pictured) <= body_width;
            let whole = if picture {
                pictured
            } else {
                format!(
                    " {} {}{failed}",
                    reaction_label(&reaction.key, emotes.catalog),
                    reaction.count
                )
            };
            let chip = truncate(&whole, body_width);
            let chip_width = width(&chip);
            if col + chip_width > max_width && !hits.is_empty() {
                let full = std::mem::replace(&mut spans, vec![Span::raw(INDENT)]);
                rows.push(Row {
                    hits: std::mem::take(&mut hits),
                    emotes: std::mem::take(&mut spots),
                    ..Row::plain(Line::from(full), Some(i))
                });
                col = INDENT.len();
            }
            if picture {
                spots.push(EmoteSpot {
                    col: col as u16 + 1,
                    url: key.to_owned(),
                });
            }
            let role = if reaction.own {
                Role::ReactionOwn
            } else {
                Role::Reaction
            };
            match chip.strip_suffix(FAILED_CHIP) {
                Some(head) if reaction.failed => {
                    spans.push(Span::styled(format!("{head} "), theme.style(role)));
                    // Red, on the chip's own background.
                    spans.push(Span::styled(
                        "✕",
                        theme.style(role).patch(theme.style(Role::Error)),
                    ));
                    spans.push(Span::styled(" ", theme.style(role)));
                }
                _ => spans.push(Span::styled(chip, theme.style(role))),
            }
            hits.push((col as u16, (col + chip_width) as u16, HitId::Reaction(i, r)));
            col += chip_width;
            if col < max_width {
                spans.push(Span::raw(" "));
                col += 1;
            }
        }
        if !hits.is_empty() {
            rows.push(Row {
                hits,
                emotes: spots,
                ..Row::plain(Line::from(spans), Some(i))
            });
        }
        if let Some(thread) = &message.thread {
            rows.push(thread_row(thread, i, body_width, theme));
        }
        // A further message of a run: the dot, on its first line only (the rows a long
        // line is wrapped onto keep the indent).
        if before.further
            && let Some(row) = rows.get_mut(first_line)
            && put_dot(&mut row.line, theme)
            && let Some(part) = &mut row.audio
        {
            // A voice message that plays is drawn over: the dot stays (see `sound_row`).
            part.dot = true;
        }
    }
    for row in &mut rows[start..] {
        row.source = i;
    }
    cut_short
}

/// The line under a message that started a thread: how many replies, and who said
/// what last. Clicking it opens the thread.
fn thread_row(thread: &ThreadSummary, msg: usize, body_width: usize, theme: &Theme) -> Row {
    let count = match thread.replies {
        1 => "💬 1 reply".to_owned(),
        n => format!("💬 {n} replies"),
    };
    let count = truncate(&count, body_width);
    let mut link = Style {
        fg: theme.style(Role::Link).fg,
        ..Style::new()
    };
    let mut used = width(&count);
    let mut spans = vec![Span::raw(INDENT)];
    if thread.unread {
        link = link.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(count, link));
    let mut more = |text: String, style: Style| {
        let text = truncate(&text, body_width - used);
        // Not worth a lone "…".
        if width(&text) > 1 {
            used += width(&text);
            spans.push(Span::styled(text, style));
        }
    };
    if thread.unread {
        more(" · new".to_owned(), link);
    }
    if let Some((sender, text)) = &thread.latest {
        let text = text.replace('\n', " ");
        more(
            format!(" · {sender}: {text}"),
            theme.style(Role::ReplyQuote),
        );
    }
    let start = INDENT.len() as u16;
    Row {
        hits: vec![(start, start + used as u16, HitId::Thread(msg))],
        ..Row::plain(Line::from(spans), Some(msg))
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

#[allow(clippy::too_many_arguments)]
fn push_poll_rows(
    rows: &mut Vec<Row>,
    i: usize,
    message: &Message,
    poll: &crate::model::PollInfo,
    body_width: usize,
    max_width: usize,
    theme: &Theme,
    text_style: Style,
    repeated_shield: bool,
) {
    let fg_only = |role: Role| Style {
        fg: theme.style(role).fg,
        ..Style::new()
    };
    let muted = fg_only(Role::Muted);
    let accent = fg_only(Role::StatusKey).add_modifier(Modifier::BOLD);
    let bold_text = text_style.add_modifier(Modifier::BOLD);

    // Question header, wrapped to fit after the icon.
    let q_prefix = "📊 ";
    let q_width = body_width.saturating_sub(width(q_prefix)).max(1);
    let q_lines = wrap(&poll.question, q_width);
    for (idx, line) in q_lines.into_iter().enumerate() {
        let mut spans = vec![Span::raw(INDENT)];
        if idx == 0 {
            spans.push(Span::styled(q_prefix, accent));
        } else {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::styled(line, bold_text));
        rows.push(Row::plain(Line::from(spans), Some(i)));
    }

    // Answer rows.
    let shows_counts = poll.shows_counts();
    let winner_max = poll.winner_max();
    let clickable = !poll.ended && message.state == SendState::Sent;
    for (a_idx, answer) in poll.answers.iter().enumerate() {
        let is_winner = winner_max > 0 && answer.votes == winner_max;
        let mark = match (poll.is_multi(), answer.own) {
            (false, true) => "● ",
            (false, false) => "○ ",
            (true, true) => "[✓] ",
            (true, false) => "[ ] ",
        };
        let mark_style = if answer.own || is_winner {
            accent
        } else {
            muted
        };
        let text_role = if is_winner || answer.own {
            bold_text
        } else {
            text_style
        };

        let push_answer_row = |rows: &mut Vec<Row>, spans: Vec<Span<'static>>, used: usize| {
            let start_col = INDENT.len() as u16;
            let end_col = (INDENT.len() + used).min(max_width) as u16;
            let hits = if clickable && end_col > start_col {
                vec![(start_col, end_col, HitId::PollAnswer(i, a_idx))]
            } else {
                Vec::new()
            };
            rows.push(Row {
                hits,
                ..Row::plain(Line::from(spans), Some(i))
            });
        };

        let mark_w = width(mark);
        let wrapped = super::wrap_choice(mark, &answer.text, body_width);
        let last_idx = wrapped.len().saturating_sub(1);
        if shows_counts {
            let pct = if poll.total_voters > 0 {
                ((u64::from(answer.votes) * 100) / u64::from(poll.total_voters)).min(100)
            } else {
                0
            };
            let win_tag = if is_winner { " ★" } else { "" };
            let count_str = format!(" {} ({pct}%){win_tag}", answer.votes);
            let bar_w = if body_width >= 30 {
                (body_width / 4).clamp(4, 12)
            } else {
                0
            };
            let bar = if bar_w > 0 {
                let mut filled = if poll.total_voters > 0 {
                    ((u64::from(answer.votes) * bar_w as u64 + u64::from(poll.total_voters) / 2)
                        / u64::from(poll.total_voters))
                    .min(bar_w as u64) as usize
                } else {
                    0
                };
                if answer.votes > 0 && filled == 0 {
                    filled = 1;
                }
                format!(
                    " {}{}",
                    "█".repeat(filled),
                    "░".repeat(bar_w.saturating_sub(filled))
                )
            } else {
                String::new()
            };
            let bar_style = if is_winner || answer.own {
                accent
            } else {
                fg_only(Role::Link)
            };
            let count_style = if is_winner { accent } else { muted };
            let suffix_w = width(&bar) + width(&count_str);
            for (line_i, (prefix, part)) in wrapped.into_iter().enumerate() {
                let p_style = if line_i == 0 { mark_style } else { text_role };
                let mut used = width(&prefix) + width(&part);
                let mut spans = vec![
                    Span::raw(INDENT),
                    Span::styled(prefix, p_style),
                    Span::styled(part, text_role),
                ];
                if line_i == last_idx {
                    if used + suffix_w <= body_width {
                        if !bar.is_empty() {
                            spans.push(Span::styled(bar.clone(), bar_style));
                        }
                        spans.push(Span::styled(count_str.clone(), count_style));
                        used += suffix_w;
                        push_answer_row(rows, spans, used);
                    } else {
                        push_answer_row(rows, spans, used);
                        let indent = " ".repeat(mark_w);
                        let mut stats_spans = vec![Span::raw(INDENT), Span::raw(indent)];
                        let mut stats_used = mark_w;
                        if !bar.is_empty() {
                            let trimmed_bar = bar.trim_start().to_owned();
                            stats_used += width(&trimmed_bar);
                            stats_spans.push(Span::styled(trimmed_bar, bar_style));
                            stats_used += width(&count_str);
                            stats_spans.push(Span::styled(count_str.clone(), count_style));
                        } else {
                            let trimmed_count = count_str.trim_start().to_owned();
                            stats_used += width(&trimmed_count);
                            stats_spans.push(Span::styled(trimmed_count, count_style));
                        }
                        push_answer_row(rows, stats_spans, stats_used);
                    }
                } else {
                    push_answer_row(rows, spans, used);
                }
            }
        } else {
            for (line_i, (prefix, part)) in wrapped.into_iter().enumerate() {
                let p_style = if line_i == 0 { mark_style } else { text_role };
                let used = width(&prefix) + width(&part);
                let spans = vec![
                    Span::raw(INDENT),
                    Span::styled(prefix, p_style),
                    Span::styled(part, text_role),
                ];
                push_answer_row(rows, spans, used);
            }
        }
    }

    // Footer metadata line: visibility, choice cap, voter count (when disclosed/ended), and marker.
    let mut meta = Vec::new();
    if poll.ended {
        meta.push("ended".to_owned());
    }
    meta.push(if poll.disclosed {
        "disclosed".to_owned()
    } else {
        "undisclosed".to_owned()
    });
    if poll.is_multi() {
        meta.push(format!("up to {}", poll.effective_max()));
    } else {
        meta.push("single choice".to_owned());
    }
    if shows_counts {
        meta.push(format!(
            "{} voter{}",
            poll.total_voters,
            if poll.total_voters == 1 { "" } else { "s" }
        ));
    } else {
        meta.push("results hidden until ended".to_owned());
    }
    let meta_text = truncate(&meta.join(" · "), body_width);
    let mut footer_spans = vec![Span::raw(INDENT), Span::styled(meta_text.clone(), muted)];
    let col = INDENT.len() + width(&meta_text);
    let parts = marker(message, repeated_shield);
    if parts.is_empty() {
        rows.push(Row::plain(Line::from(footer_spans), Some(i)));
    } else if col + 1 + marker_width(&parts) <= max_width {
        push_marker(&mut footer_spans, parts, fg_only);
        rows.push(Row::plain(Line::from(footer_spans), Some(i)));
    } else {
        rows.push(Row::plain(Line::from(footer_spans), Some(i)));
        for line in marker_lines(parts, body_width, fg_only) {
            rows.push(Row::plain(line, Some(i)));
        }
    }
}

/// Everything the rows depend on: they are laid out again when any of it changes.
#[derive(PartialEq)]
#[cfg_attr(test, derive(Default))]
struct RowKey {
    room: String,
    messages: u64,
    width: usize,
    /// Changes whenever a theme is (re)loaded, even under the same name.
    theme: String,
    revealed: Option<usize>,
    /// Changes when a picture arrives or fails, which may change its height.
    images: u64,
    /// What decides about link previews: one arrives, the mode or the room's encryption
    /// changes, or who is ignored (which decides about custom emoji pictures too).
    previews: (u64, LinkPreviews, bool, u64),
    /// Changes when image packs arrive: reactions show their shortcodes.
    emotes: u64,
    /// Changes when a custom emoji's picture arrives or goes: two cells or its name.
    emote_pictures: u64,
    /// Changes when a transcript or translation comes, goes, is hidden or shown.
    notes: u64,
    /// Changes when the room is found to continue an older one (see `Lay::way_back`).
    way_back: bool,
    /// The style of the dates beside the times, and today: changes at midnight.
    dates: Dates,
    /// Whether messages of a few emoji are drawn big: the setting, and what can.
    big: jumbo::Support,
}

/// Hand-written: the room's id and the theme's name stay out of logs.
impl std::fmt::Debug for RowKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowKey")
            .field("messages", &self.messages)
            .field("width", &self.width)
            .field("revealed", &self.revealed)
            .field("images", &self.images)
            .field("previews", &self.previews)
            .field("emotes", &self.emotes)
            .field("emote_pictures", &self.emote_pictures)
            .field("notes", &self.notes)
            .field("way_back", &self.way_back)
            .field("dates", &self.dates)
            .field("big", &self.big)
            .finish_non_exhaustive()
    }
}

/// If `id` targets a message, returns the same part pointing at message index `to`.
fn renumber_hit(id: HitId, to: usize) -> HitId {
    match id {
        HitId::Message(_) => HitId::Message(to),
        HitId::Reaction(_, r) => HitId::Reaction(to, r),
        HitId::Link(_, link) => HitId::Link(to, link),
        HitId::Image(_) => HitId::Image(to),
        HitId::PlayMedia(_) => HitId::PlayMedia(to),
        HitId::PollAnswer(_, answer) => HitId::PollAnswer(to, answer),
        HitId::Thread(_) => HitId::Thread(to),
        HitId::CopyCode(_, block) => HitId::CopyCode(to, block),
        HitId::ReplyQuote(_) => HitId::ReplyQuote(to),
        HitId::Sender(_) => HitId::Sender(to),
        HitId::NoteButton(_, kind) => HitId::NoteButton(to, kind),
        HitId::Pane(_)
        | HitId::Room(_)
        | HitId::BarRoom(_)
        | HitId::RoomFilter
        | HitId::ComposerText
        | HitId::Field(_)
        | HitId::Input(_)
        | HitId::InputLabel(_)
        | HitId::Emoji(_)
        | HitId::Setting(..)
        | HitId::Splitter
        | HitId::Button(_)
        | HitId::Do(_)
        | HitId::Backdrop
        | HitId::Overlay
        | HitId::PopupEscape
        | HitId::Attachment(_)
        | HitId::AttachmentPlay(_)
        | HitId::Palette(_)
        | HitId::GlobalSearch(_)
        | HitId::Complete(_)
        | HitId::Menu(_)
        | HitId::KeybindRow(_)
        | HitId::KeybindBtn(_)
        | HitId::IgnoredRow(_)
        | HitId::IgnoredUnignore(_)
        | HitId::ReportIgnoreToggle
        | HitId::ReportSubmit
        | HitId::UserSearchRow(_)
        | HitId::UserSearchInfo(_)
        | HitId::UserInfoRow(_)
        | HitId::UserInfoCopy
        | HitId::UserInfoBanSubmit
        | HitId::UserInfoRoleOption(_)
        | HitId::OwnProfileSlot(_)
        | HitId::PinnedRow(_)
        | HitId::PinnedUnpin(_)
        | HitId::ReasonConfirmBtn(_)
        | HitId::Toast
        | HitId::ToastDetails
        | HitId::PollFormSlot(_)
        | HitId::PollFormRemove(_)
        | HitId::PollFormMaxStep(_)
        | HitId::PollVoteAnswer(_)
        | HitId::PollVoteBtn(_)
        | HitId::StickerRow(_)
        | HitId::StickerPackGlobal
        | HitId::EmojiPackGlobal(_)
        | HitId::EmojiCategory(_)
        | HitId::QuickReact(_)
        | HitId::QuickReactMore
        | HitId::DetailsFlip
        | HitId::DetailsCopy
        | HitId::DoctorCopy
        | HitId::CrashNoteView
        | HitId::CrashNoteCopy
        | HitId::CrashNoteHide
        | HitId::CrashNoteClear
        | HitId::PasteText
        | HitId::ThreadRow(_)
        | HitId::ThreadsMore
        | HitId::ThreadsMine
        | HitId::GalleryRow(_)
        | HitId::GalleryMore
        | HitId::ViewerStep(_)
        | HitId::ViewerPlay
        | HitId::Collect(_)
        | HitId::KeywordRow(_)
        | HitId::KeywordRemove(_)
        | HitId::SavedRow(_)
        | HitId::SavedRemind(_)
        | HitId::SavedRemove(_)
        | HitId::SavedGap
        | HitId::ReminderChoice(_)
        | HitId::ReminderDue
        | HitId::StatusMentions
        | HitId::StatusPlayback
        | HitId::AudioSpeed
        | HitId::StatusRecording
        | HitId::StatusUpload
        | HitId::UpdateReload
        | HitId::WorkerRestart
        | HitId::KeyBar(_)
        | HitId::ComposerSend => id,
    }
}

/// See [`RowCache::asks_for_colours`].
pub(crate) const COLOUR_TRIES: u8 = 20;

/// The laid-out rows of the open room, reused between frames while nothing that
/// affects them has changed.
pub struct RowCache {
    key: RowKey,
    rows: Vec<Row>,
    /// The links to ask the homeserver about (see `Layout::wants`).
    wants: Vec<(usize, String)>,
    /// The custom emoji pictures to fetch (see `Layout::emote_wants`).
    emote_wants: Vec<(usize, String)>,
    /// What the rows of each message were laid out from: when anything changes, those
    /// of the messages that are as they were are kept.
    memo: memo::Memo,
    /// How often the room was laid out again only for the colours of its code, since all of
    /// it had them (see [`RowCache::asks_for_colours`]).
    colour_tries: u8,
    /// What was at the bottom of the view when it was last drawn scrolled up.
    anchor: Option<Anchor>,
}

impl RowCache {
    /// Whether it is worth laying the room out again for the colours of its code: some was
    /// left without them for now (see [`crate::highlight::colour`]). Asked with the app's
    /// `timeline_rev`, which has to rise after a yes: nothing more is asked for until the
    /// room was drawn with it, as it may be out of sight for long. And only [`COLOUR_TRIES`]
    /// times while some code goes without: a message can hold more blocks than are
    /// remembered, and would never be done.
    pub(crate) fn asks_for_colours(&mut self, rev: u64) -> bool {
        let asks = self.key.messages == rev
            && self.colour_tries < COLOUR_TRIES
            && self.memo.is_cut_short();
        if asks {
            self.colour_tries += 1;
        }
        asks
    }
}

/// Hand-written: the rows are the room's messages, the key names the room, and the
/// wanted ones are addresses from messages; how many there are is shown.
impl std::fmt::Debug for RowCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowCache")
            .field("key", &self.key)
            .field("rows", &self.rows.len())
            .field("wants", &self.wants.len())
            .field("emote_wants", &self.emote_wants.len())
            .field("colour_tries", &self.colour_tries)
            .field("memo", &self.memo)
            .field("anchor", &self.anchor)
            .finish_non_exhaustive()
    }
}

/// Pins the view to a message while the rows around it change: new messages below,
/// a picture whose size becomes known, another width.
#[derive(Clone)]
struct Anchor {
    /// The message the bottom row of the view belonged to.
    id: String,
    /// Rows of that message below the bottom row of the view.
    below: usize,
    /// The scroll position this was recorded at.
    scroll: usize,
}

/// Hand-written: which message it is stays out of logs.
impl std::fmt::Debug for Anchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anchor")
            .field("below", &self.below)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

/// Human-readable banner wording for an active room call.
pub fn format_call_banner(participants: usize) -> String {
    match participants {
        1 => "call in progress · 1 person".to_owned(),
        n => format!("call in progress · {n} people"),
    }
}

fn draw_call_banner(
    frame: &mut Frame,
    hits: &mut crate::ui::hit::HitMap,
    theme: &Theme,
    banner_rect: Rect,
    text: &str,
    decline: bool,
) {
    let open_label = " Open call ";
    let decline_label = " Decline ";
    let open_w = width(open_label) as u16;
    let decline_w = if decline {
        width(decline_label) as u16
    } else {
        0
    };
    let gap = if decline { 1 } else { 0 };
    let buttons_w = open_w + gap + decline_w;

    if banner_rect.width > buttons_w {
        let right_pad = u16::from(banner_rect.width >= buttons_w + 3);
        let mut right = banner_rect.right() - right_pad;
        if decline {
            let decline_rect = Rect::new(right - decline_w, banner_rect.y, decline_w, 1);
            frame.render_widget(
                Line::from(Span::styled(decline_label, theme.style(Role::Pill))),
                decline_rect,
            );
            hits.add(decline_rect, HitId::Do(Action::DeclineCall));
            right = decline_rect.x - 1;
        }
        let open_rect = Rect::new(right - open_w, banner_rect.y, open_w, 1);
        let text_w = open_rect.x.saturating_sub(banner_rect.x + 1);
        let label = truncate(text, text_w as usize);
        frame.render_widget(
            Line::from(Span::styled(label, theme.style(Role::Banner))),
            Rect::new(banner_rect.x, banner_rect.y, open_rect.x - banner_rect.x, 1),
        );
        frame.render_widget(
            Line::from(Span::styled(open_label, theme.style(Role::Pill))),
            open_rect,
        );
        hits.add(open_rect, HitId::Do(Action::OpenCall));
    } else {
        let open_fit = open_w.min(banner_rect.width);
        let open_rect = Rect::new(banner_rect.x, banner_rect.y, open_fit, 1);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(open_label, open_fit as usize),
                theme.style(Role::Pill),
            )),
            open_rect,
        );
        hits.add(open_rect, HitId::Do(Action::OpenCall));
        if decline && banner_rect.width > open_fit + 1 {
            let x = open_rect.right() + 1;
            let rem = banner_rect.right() - x;
            let dec_fit = decline_w.min(rem);
            let decline_rect = Rect::new(x, banner_rect.y, dec_fit, 1);
            frame.render_widget(
                Line::from(Span::styled(
                    truncate(decline_label, dec_fit as usize),
                    theme.style(Role::Pill),
                )),
                decline_rect,
            );
            hits.add(decline_rect, HitId::Do(Action::DeclineCall));
        }
    }
}

/// The banner over a replaced room: where it continues and, when it names a room,
/// the button that goes there (as the call banner's, on the right; on a narrow screen
/// first, so that it can still be clicked).
fn draw_replaced_banner(
    frame: &mut Frame,
    hits: &mut crate::ui::hit::HitMap,
    theme: &Theme,
    banner_rect: Rect,
    text: &str,
    go: bool,
) {
    if !go {
        frame.render_widget(
            Line::from(Span::styled(
                truncate(text, banner_rect.width as usize),
                theme.style(Role::Banner),
            )),
            banner_rect,
        );
        return;
    }
    let go_label = " Go to new room ";
    let go_w = width(go_label) as u16;
    // Room for a few letters of the text besides the button, or the button alone.
    if banner_rect.width >= go_w + 8 {
        let right_pad = u16::from(banner_rect.width >= go_w + 11);
        let go_rect = Rect::new(
            banner_rect.right() - right_pad - go_w,
            banner_rect.y,
            go_w,
            1,
        );
        let text_w = go_rect.x.saturating_sub(banner_rect.x + 1);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(text, text_w as usize),
                theme.style(Role::Banner),
            )),
            Rect::new(banner_rect.x, banner_rect.y, go_rect.x - banner_rect.x, 1),
        );
        frame.render_widget(
            Line::from(Span::styled(go_label, theme.style(Role::Pill))),
            go_rect,
        );
        hits.add(go_rect, HitId::Do(Action::GoToNewRoom));
    } else {
        let go_fit = go_w.min(banner_rect.width);
        let go_rect = Rect::new(banner_rect.x, banner_rect.y, go_fit, 1);
        frame.render_widget(
            Line::from(Span::styled(
                truncate(go_label, go_fit as usize),
                theme.style(Role::Pill),
            )),
            go_rect,
        );
        hits.add(go_rect, HitId::Do(Action::GoToNewRoom));
    }
}

/// Builds the timeline pane title (`#room`, `@person`, or `Thread · …`), appending
/// ` · via <networks>` for bridged rooms. When the full title does not fit in
/// `max_width`, the room name is shortened first so ` · via …` stays visible.
fn timeline_title(
    prefix: &str,
    name: &str,
    bridges: &[String],
    in_thread: bool,
    max_width: usize,
) -> String {
    let head = if in_thread {
        format!("Thread · {prefix}")
    } else {
        prefix.to_owned()
    };
    if bridges.is_empty() {
        return format!("{head}{name}");
    }
    let via = format!(" · via {}", bridges.join(", "));
    let full = format!("{head}{name}{via}");
    if width(&full) <= max_width {
        return full;
    }
    let head_w = width(&head);
    let via_w = width(&via);
    let min_name = width(name).min(2);
    if head_w + via_w + min_name <= max_width {
        let name_budget = max_width - head_w - via_w;
        return format!("{head}{}{via}", truncate(name, name_budget));
    }
    let short_name = truncate(name, min_name);
    let via_budget = max_width.saturating_sub(head_w + width(&short_name));
    let short_via = truncate(&via, via_budget);
    truncate(&format!("{head}{short_name}{short_via}"), max_width)
}

/// Draws the timeline into `area`. `popup`: where the completion popup goes over it
/// later in this frame.
pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, popup: Option<Rect>) {
    // (A borrow of the list of rooms alone: the rest of the app is written to below.)
    let room = match app.open_index() {
        Some(open) => app.rooms.get(open),
        None => None,
    };
    let Some(room) = room else {
        let block = super::pane_block(app, Pane::Timeline, "No room");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        app.hits.add(area, HitId::Pane(Pane::Timeline));
        let text = if app.initial_sync_pending() {
            " Connecting…"
        } else {
            " No rooms yet."
        };
        let line = Line::from(Span::styled(text, app.theme.style(Role::Muted)));
        crate::ui::draw_line(frame.buffer_mut(), inner, &line);
        return;
    };
    let prefix = if room.direct { "@" } else { "#" };
    let in_thread = app.threads.open.is_some();
    // The mouse's way out of a thread, at the right end of the title row.
    let back = " ← back ";
    let back_width = width(back) as u16;
    // Pane border: 2 corner cells + " 2 " prefix (3) + trailing " " (1) = 6 cells.
    let full_title_budget = usize::from(area.width.saturating_sub(6));
    let title_budget = if in_thread && !room.bridges.is_empty() {
        let with_back = usize::from(area.width.saturating_sub(back_width + 9));
        let head_w = width("Thread · ") + width(prefix);
        let via_w = width(" · via ") + width(&room.bridges.join(", "));
        if with_back >= head_w + via_w + width(&room.name).min(2) {
            with_back
        } else {
            full_title_budget
        }
    } else {
        full_title_budget
    };
    let title = timeline_title(prefix, &room.name, &room.bridges, in_thread, title_budget);
    let mut block = super::pane_block(app, Pane::Timeline, &title);
    if let Some(who) = &room.typing {
        block = block.title_bottom(Line::from(Span::styled(
            format!(" {who} is typing… "),
            app.theme.style(Role::Muted),
        )));
    }
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Pane(Pane::Timeline));
    super::roominfo::title_hit(&mut app.hits, area, &title);
    if in_thread && area.width > back_width + width(&title) as u16 + 8 {
        let rect = Rect::new(area.right() - back_width - 2, area.y, back_width, 1);
        frame.render_widget(
            Line::from(Span::styled(back, app.theme.style(Role::Pill))),
            rect,
        );
        app.hits.add(rect, HitId::Do(Action::CloseThread));
    }
    if inner.width < 2 || inner.height == 0 {
        return;
    }
    let theme = &app.theme;
    if let Some(ring) = app.ringing_call.clone() {
        let banner_rect = Rect::new(inner.x, inner.y, inner.width, 1);
        let text = if ring.room_id == room.id {
            format!(" Incoming call from {}", ring.caller)
        } else {
            format!(" Incoming call from {} in {}", ring.caller, ring.room_name)
        };
        draw_call_banner(frame, &mut app.hits, theme, banner_rect, &text, true);
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
        if inner.height == 0 {
            return;
        }
    } else if !room.is_pending() && room.call_participants > 0 {
        let banner_rect = Rect::new(inner.x, inner.y, inner.width, 1);
        let text = format!(" {}", format_call_banner(room.call_participants));
        draw_call_banner(frame, &mut app.hits, theme, banner_rect, &text, false);
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
        if inner.height == 0 {
            return;
        }
    }
    // A room replaced by another one says so, and leads there.
    if !room.is_pending()
        && let Some((text, go)) = app.replaced_banner()
    {
        let banner_rect = Rect::new(inner.x, inner.y, inner.width, 1);
        draw_replaced_banner(frame, &mut app.hits, theme, banner_rect, &text, go);
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
        if inner.height == 0 {
            return;
        }
    }
    // Someone's identity changed: said above the messages, never in the way of sending.
    if !room.is_pending()
        && let Some(banner) = app.identities.banner(&room.id)
    {
        let rows = super::identity::banner_rows(banner, inner.width, inner.height);
        let banner_rect = Rect::new(inner.x, inner.y, inner.width, rows);
        super::identity::draw_banner(frame, &mut app.hits, theme, banner_rect, banner);
        inner.y += rows;
        inner.height = inner.height.saturating_sub(rows);
        if inner.height == 0 {
            return;
        }
    }
    if room.is_pending() {
        let (prompt, actions): (&str, &[(&str, Action)]) = if room.kind == RoomKind::Invite {
            (
                " You are invited to this room.",
                &[
                    (" Accept ", Action::AcceptInvite),
                    (" Decline ", Action::DeclineInvite),
                ],
            )
        } else {
            (
                " You asked to join this room — waiting for approval.",
                &[(" Withdraw ", Action::WithdrawKnock)],
            )
        };
        let line = Line::from(Span::styled(prompt, theme.style(Role::Muted)));
        crate::ui::draw_line(frame.buffer_mut(), inner, &line);
        if inner.height > 2 {
            let mut x = inner.x + 1;
            for &(label, action) in actions {
                let w = (width(label) as u16).min(inner.right().saturating_sub(x));
                let rect = Rect::new(x, inner.y + 2, w, 1);
                frame.render_widget(
                    Line::from(Span::styled(label, theme.style(Role::Pill))),
                    rect,
                );
                app.hits.add(rect, HitId::Do(action));
                x += w + 2;
            }
        }
        return;
    }
    if app.timeline.detached {
        let banner_rect = Rect::new(inner.x, inner.y, inner.width, 1);
        let new_note = if app.timeline.detached_new > 0 {
            format!(" · {} new", app.timeline.detached_new)
        } else {
            String::new()
        };
        let text = match app.keymap.jump_to_newest_label() {
            Some(key) => {
                format!(" viewing older messages{new_note} · {key} / click to return to now")
            }
            None => format!(" viewing older messages{new_note} · click to return to now"),
        };
        let label = truncate(&text, banner_rect.width as usize);
        frame.render_widget(
            Line::from(Span::styled(label, theme.style(Role::Banner))),
            banner_rect,
        );
        app.hits
            .add(banner_rect, HitId::Button(Button::JumpToNewest));
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
        if inner.height == 0 {
            return;
        }
    }
    if room.messages.is_empty() {
        let ready =
            !app.timeline.loading_older && (app.sync.is_none() || app.timeline.reached_start);
        // What could not be loaded is not an empty room.
        let failed = !app.timeline.loading_older && app.timeline.older_failed.is_some();
        let text = if failed {
            " Could not load the messages; trying again soon."
        } else if ready {
            " No messages yet."
        } else {
            " Loading messages…"
        };
        frame.render_widget(
            Line::from(Span::styled(text, theme.style(Role::Muted))),
            inner,
        );
        // Ask for history: an empty view may just not have loaded any yet.
        app.timeline.want_older = true;
        app.timeline.at_top = true;
        app.timeline.want_newer = false;
        app.timeline.view_full = false;
        if ready {
            // Nothing visible exists (e.g. an empty room or all messages ignored),
            // so treat the frame as drawn to let unread/read-marker settling finish.
            app.timeline.drawn = true;
        }
        return;
    }

    // The last column is kept free for the scrollbar.
    let content = Rect::new(inner.x, inner.y, inner.width - 1, inner.height);
    // Spoilers are uncovered while their message is selected.
    let revealed = app
        .timeline
        .selected
        .filter(|i| room.messages.get(*i).is_some_and(|m| m.has_spoiler()));
    let key = RowKey {
        room: room.id.clone(),
        messages: app.timeline_rev,
        width: content.width as usize,
        theme: app.theme_rev.to_string(),
        revealed,
        images: app.images.layout_rev,
        previews: (
            app.previews.rev,
            app.link_previews,
            room.encrypted,
            // The people themselves, not how many: one may take another's place.
            {
                let mut hasher = DefaultHasher::new();
                app.ignored_users.hash(&mut hasher);
                hasher.finish()
            },
        ),
        emotes: app.emotes.rev,
        emote_pictures: app.images.emote_rev,
        notes: app.notes().rev,
        way_back: room.lineage.predecessor.is_some(),
        dates: app.dates(),
        big: jumbo::Support::of(app),
    };
    let previous = app.row_cache.take();
    let mut cache = match previous {
        Some(cache) if cache.key == key => cache,
        mut previous => {
            let anchor = previous
                .as_mut()
                .filter(|old| old.key.room == key.room)
                .and_then(|old| old.anchor.take());
            let view = PreviewView {
                store: &app.previews,
                mode: app.link_previews,
                encrypted: room.encrypted,
                ignored: &app.ignored_users,
            };
            let emote_view = EmoteView {
                catalog: &app.emotes.catalog,
                ignored: &app.ignored_users,
            };
            let lay = Lay::new(
                content.width as usize,
                theme,
                revealed,
                &app.images,
                Some(&view),
                &emote_view,
            )
            .with_dates(key.dates)
            .with_big(key.big);
            // Transcripts and translations go under their messages.
            let notes = memo::NoteView {
                notes: app.notes(),
                current: &|message, kind, note| app.note_current(message, kind, note),
            };
            // Only the messages that changed are laid out again (see `memo`).
            let cache = memo::lay_out(
                room,
                &lay,
                &notes,
                app.theme_rev,
                app.read_markers,
                key,
                previous,
            );
            let rows = &cache.rows;
            // Reading older messages (or paging forwards in a detached view): keep the
            // same bottom row on screen when messages arrive below or change height.
            if let Some(anchor) = anchor
                && (app.timeline.scroll > 0 || app.timeline.detached)
                && let Some(at) = room.messages.iter().position(|m| m.id == anchor.id)
                && let Some(last) = rows.iter().rposition(|row| row.source == at)
                && let Some(first) = rows.iter().position(|row| row.source == at)
            {
                let bottom = last.saturating_sub(anchor.below).max(first);
                let pinned = rows.len() - 1 - bottom;
                // What the user scrolled since then still counts.
                app.timeline.scroll = pinned
                    .saturating_add(app.timeline.scroll)
                    .saturating_sub(anchor.scroll);
            }
            cache
        }
    };
    let rows = &cache.rows;
    // The sound that loads or plays, where it is in this room: rows of its message look
    // different meanwhile, without being laid out again.
    let sound = app.audio_in(room);
    let height = content.height as usize;
    let max_scroll = rows.len().saturating_sub(height);

    let view = &mut app.timeline;
    // Height changed since the last draw (resize, phone keyboard, composer or banner
    // height change): fit the scroll position to the new height once, keeping the
    // selected message in view if it was visible before (and leaving a view that
    // follows the newest or scrolled away from selection where it is).
    let height_changed = view.page != 0 && view.page != height;
    let keep_selected = height_changed && view.selected_in_view;
    view.drawn = true;
    view.view_full = rows.len() > height;
    view.page = height;
    view.scroll = view.scroll.min(max_scroll);
    let mut top = max_scroll - view.scroll;
    if view.reveal_unread {
        view.reveal_unread = false;
        // The "new" line goes to the top of the view when what is below it does not
        // fit; when it does, the newest message stays at the bottom.
        if let Some(at) = room
            .messages
            .iter()
            .position(|m| m.kind == MsgKind::ReadMarker)
            && let Some(line) = rows.iter().position(|row| row.source == at)
        {
            top = line.min(max_scroll);
            view.scroll = max_scroll - top;
        }
    }
    if view.reveal_selected || keep_selected {
        view.reveal_selected = false;
        if let Some(selected) = view.selected {
            let first = rows.iter().position(|r| r.msg == Some(selected));
            let last = rows.iter().rposition(|r| r.msg == Some(selected));
            if let (Some(first), Some(last)) = (first, last) {
                // The find bar lies over the top rows; a found message goes below it.
                let covered = if matches!(app.modal, Some(crate::modal::Modal::Search(_))) {
                    4.min(height.saturating_sub(1))
                } else {
                    0
                };
                if first < top + covered {
                    top = first.saturating_sub(covered);
                } else if last >= top + height {
                    top = (last + 1 - height).min(first);
                }
                view.scroll = max_scroll - top.min(max_scroll);
                top = max_scroll - view.scroll;
            }
        }
    }
    let selected = view.selected;
    let scroll = view.scroll;

    // Showing the oldest loaded row: more history is wanted.
    view.want_older = top == 0;
    view.at_top = top == 0;
    // Showing the newest loaded row in a detached slice: more forward history is wanted.
    view.want_newer = view.detached && !view.reached_end && scroll == 0;

    // A short conversation sits at the bottom, next to the composer.
    let pad = height.saturating_sub(rows.len()) as u16;
    // The message whose buttons are still to be put on a row with room for them.
    let mut waiting: Option<(usize, notes::Buttons)> = None;
    let mut selected_in_view = false;
    for (n, row) in rows.iter().skip(top).take(height).enumerate() {
        let rect = Rect::new(content.x, content.y + pad + n as u16, content.width, 1);
        if let Some(msg) = row.msg {
            if selected == Some(msg) {
                selected_in_view = true;
                frame
                    .buffer_mut()
                    .set_style(rect, theme.style(Role::MessageSelected));
            }
            app.hits.add(rect, HitId::Message(msg));
        }
        // A read marker at the end of the row stays where it is, and its gap with it.
        let kept = row.audio.map_or(0, |part| part.marker).min(rect.width);
        let left = rect.width - kept;
        let room_left = usize::from(left).saturating_sub(if kept > 0 { 2 } else { 0 });
        let speed = app.audio_bar_speed();
        let sounding = row
            .audio
            .zip(sound)
            .filter(|(_, (at, _))| *at == row.source)
            .and_then(|(part, (at, view))| {
                let message = room.messages.get(at)?;
                let widths = (room_left, usize::from(rect.width));
                sound_row(part, view, speed, message, widths, theme, &mut app.images)
            });
        match &sounding {
            Some((line, _)) => {
                super::draw_line(frame.buffer_mut(), rect, &row.line);
                // What the row said is gone from under the sound, with its underlines
                // (a link in a file name); the row's colours stay.
                let buffer = frame.buffer_mut();
                for x in rect.x..rect.x + left {
                    if let Some(cell) = buffer.cell_mut((x, rect.y)) {
                        cell.set_symbol(" ");
                        cell.modifier.remove(Modifier::UNDERLINED);
                    }
                }
                // Over all of what the row said, and no further than its marker.
                let pad = usize::from(left).saturating_sub(line_width(line));
                let mut over = line.clone();
                over.spans.push(Span::raw(" ".repeat(pad)));
                super::draw_line(
                    frame.buffer_mut(),
                    Rect::new(rect.x, rect.y, left, 1),
                    &over,
                );
            }
            None => super::draw_line(frame.buffer_mut(), rect, &row.line),
        }
        for (start, end, id) in &row.hits {
            // Under a sound only the marker's part of the row is still what was laid
            // out: a click elsewhere must not reach what is no longer shown.
            if sounding.is_some() && *start < left {
                continue;
            }
            let start = (*start).min(rect.width);
            let end = (*end).min(rect.width);
            app.hits
                .add(Rect::new(rect.x + start, rect.y, end - start, 1), *id);
        }
        // The buttons that transcribe and translate, at the free end of the first row
        // of their message that has room for them (see `notes`).
        if let Some(msg) = row.msg {
            let lit = selected == Some(msg);
            if waiting.as_ref().is_none_or(|(of, _)| *of != msg) {
                let buttons = room
                    .messages
                    .get(msg)
                    .map(|message| notes::buttons(app, message, lit))
                    .unwrap_or_default();
                waiting = Some((msg, buttons));
            }
            let free = row.image.is_none() && sounding.is_none();
            // What the row says, and where what is aligned to its end begins.
            let (taken, end) = notes::free_part(row, usize::from(rect.width));
            if let Some((_, buttons)) = &mut waiting
                && free
                && let Some(placed) = notes::place(buttons, taken, end)
            {
                for (col, label, kind) in placed {
                    let spot = Rect::new(rect.x + col, rect.y, width(&label) as u16, 1);
                    let style = notes::button_style(theme, lit);
                    frame.render_widget(Line::from(Span::styled(label, style)), spot);
                    app.hits.add(spot, HitId::NoteButton(msg, kind));
                }
                buttons.clear();
            }
        }
        // All of the row that took the first line's place stops the sound; the speed pill
        // sits on top of it so clicking the speed cycles playback speed instead.
        if let (Some(part), Some((line, speed_cols))) = (row.audio, &sounding)
            && part.head
            && part.first
        {
            let start = (INDENT.len() as u16).min(rect.width);
            let end = (line_width(line) as u16).clamp(start, rect.width);
            app.hits.add(
                Rect::new(rect.x + start, rect.y, end - start, 1),
                HitId::PlayMedia(row.source),
            );
            if let Some((s_start, s_end)) = *speed_cols {
                let s_start = s_start.min(rect.width);
                let s_end = s_end.clamp(s_start, rect.width);
                app.hits.add(
                    Rect::new(rect.x + s_start, rect.y, s_end - s_start, 1),
                    HitId::AudioSpeed,
                );
            }
        }
    }

    app.timeline.selected_in_view = selected_in_view;

    // Pictures are painted over the rows kept free for them; what is scrolled out of
    // the view is left out. Nothing new is sent to the terminal where something is
    // drawn over it later in the frame (a popup, a corner pill, the completion popup):
    // such a transmission never arrives, and the other copies of that picture on
    // screen would stay empty (see `ImageStore::verify`). A picture already sent
    // shows around them.
    let covered = super::image::background_covered(app);
    let pills = corner_pills(app, content, scroll);
    let browser = app.platform().is_browser();
    if browser && !covered {
        let bounds = frame.area();
        for (pill_rect, ..) in &pills {
            super::push_overlay_cutout(&mut app.overlay_cutouts, bounds, *pill_rect);
        }
    }
    let overlays: Vec<Rect> = pills.iter().map(|pill| pill.0).chain(popup).collect();
    // Check the whole picture/emote rectangle against overlays so an untransmitted Kitty
    // image (or emote) never loses its data under a corner pill or completion list even
    // if its top-left cell is uncovered. In the browser, `#avatars` clips around
    // `overlay_cutouts` instead of dropping partially covered inline pictures.
    let rect_under_overlay = |area: Rect| overlays.iter().any(|overlay| overlay.intersects(area));
    let indent = INDENT.len() as u16;
    let last_visible = (top + height).min(rows.len());
    let mut n = top;
    while n < last_visible {
        let Some(slot) = rows[n].image else {
            n += 1;
            continue;
        };
        let source = rows[n].source;
        let count = rows[n..last_visible]
            .iter()
            .take_while(|row| row.source == source && row.image.is_some())
            .count();
        if let Some(msg) = room.messages.get(source)
            && let Some(info) = msg.image.as_ref()
        {
            let rect = Rect::new(
                content.x + indent,
                content.y + pad + (n - top) as u16,
                content.width.saturating_sub(indent),
                count as u16,
            );
            let pic_rect = Rect::new(rect.x, rect.y, rect.width.min(slot.cols), rect.height);
            let gif_loop = msg.is_gif_loop() && msg.state != SendState::Failed;
            let inline = super::image::Inline {
                info,
                area: rect,
                skip: slot.row,
                size: (slot.cols, slot.rows),
                play_mark: msg.is_playable() && msg.state != SendState::Failed && !gif_loop,
                gif_loop,
                covered: if browser {
                    covered
                } else {
                    covered || rect_under_overlay(pic_rect)
                },
            };
            super::image::draw_inline(frame, &mut app.images, theme, inline);
        }
        n += count;
    }
    // Big emoji: their cells are kept here, and drawn at the end of the frame, when it is
    // known what lies over them (see `jumbo`).
    let mut n = top;
    while n < last_visible {
        let Some(big) = &rows[n].big else {
            n += 1;
            continue;
        };
        let source = rows[n].source;
        let count = rows[n..last_visible]
            .iter()
            .take_while(|row| row.source == source && row.big.is_some())
            .count();
        let rect = Rect::new(
            content.x + indent,
            content.y + pad + (n - top) as u16,
            big.block.cols().min(content.width.saturating_sub(indent)),
            count as u16,
        );
        app.jumbo.put(frame.buffer_mut(), rect, big.row, &big.block);
        n += count;
    }
    // Custom emoji pictures, over the two cells kept for each. Until one can be drawn
    // (it is held back where it could be painted over, see `ImageStore::inline`) the
    // cells stay empty. The same emoji is often on screen more than once: its data
    // travels with the first copy that nothing is drawn over.
    for (n, row) in rows.iter().enumerate().take(last_visible).skip(top) {
        let y = content.y + pad + (n - top) as u16;
        for spot in &row.emotes {
            let x = content.x + spot.col;
            if x + EMOTE_CELLS.0 <= content.right() {
                let rect = Rect::new(x, y, EMOTE_CELLS.0, EMOTE_CELLS.1);
                let covered = covered || rect_under_overlay(rect);
                super::image::draw_emote(frame, &mut app.images, theme, &spot.url, rect, covered);
            }
        }
    }
    // Links of the messages that are on screen are asked about (a few at a time, once
    // each: see `PreviewStore`); the answers lay the rows out again.
    if app.can_fetch_previews()
        && !cache.wants.is_empty()
        && let (Some(first), Some(last)) = (rows.get(top), rows.get(last_visible.wrapping_sub(1)))
    {
        let on_screen = first.source..=last.source;
        for (msg, url) in &cache.wants {
            if on_screen.contains(msg) {
                app.previews.request(url);
            }
        }
    }
    // So are the custom emoji pictures of the messages on screen, a few at a time (see
    // `ImageStore::request_emotes`); each one that arrives lays the rows out again.
    if !cache.emote_wants.is_empty()
        && let (Some(first), Some(last)) = (rows.get(top), rows.get(last_visible.wrapping_sub(1)))
    {
        let on_screen = first.source..=last.source;
        app.images.request_emotes(
            cache
                .emote_wants
                .iter()
                .filter(|(msg, _)| on_screen.contains(msg))
                .map(|(_, url)| url.as_str()),
        );
    }
    // Pictures within a page of the view are fetched ahead.
    let near = top.saturating_sub(height)..(top + 2 * height).min(rows.len());
    for row in &rows[near] {
        if row.image.is_some_and(|slot| slot.row == 0)
            && let Some(info) = room.messages.get(row.source).and_then(|m| m.image.as_ref())
        {
            app.images.request(info);
        }
    }

    // Remember what is at the bottom of a scrolled or detached view, to stay there (see `Anchor`).
    let anchor = ((scroll > 0 || app.timeline.detached) && last_visible > 0)
        .then(|| {
            let bottom = last_visible - 1;
            let source = rows[bottom].source;
            let id = room.messages.get(source)?.id.clone();
            let below = rows[bottom + 1..]
                .iter()
                .take_while(|row| row.source == source)
                .count();
            (!id.is_empty()).then_some(Anchor { id, below, scroll })
        })
        .flatten();

    if max_scroll > 0 {
        let mut state = ScrollbarState::new(max_scroll + 1).position(top);
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .thumb_symbol("┃")
            .track_style(theme.style(Role::Scrollbar))
            .thumb_style(theme.style(Role::ScrollbarThumb));
        frame.render_stateful_widget(bar, inner, &mut state);
    }

    for (rect, label, hit) in pills {
        frame.render_widget(
            Line::from(Span::styled(label, theme.style(Role::Pill))),
            rect,
        );
        if let Some(hit) = hit {
            app.hits.add(rect, hit);
        }
    }
    cache.anchor = anchor;
    app.row_cache = Some(cache);
}

/// The pills in the corners of the view: what is being loaded, and the way back to the
/// newest message, with what a click on one does. Known before the pictures are drawn,
/// which must not send anything to the terminal under them.
fn corner_pills(
    app: &App,
    content: Rect,
    scroll: usize,
) -> Vec<(Rect, &'static str, Option<HitId>)> {
    let mut pills = Vec::new();
    if app.timeline.loading_older && content.width > 24 {
        let label = " loading older messages… ";
        let rect = Rect::new(content.x + 1, content.y, width(label) as u16, 1);
        pills.push((rect, label, None));
    } else if app.timeline.older_failed.is_some()
        && !app.timeline.reached_start
        && app.timeline.at_top
    {
        // Scrolling up asks again (`older_armed`), as do the sync coming back and a pause.
        // Only over the oldest message: scrolled down, it would float over newer ones.
        let label = if content.width > 52 {
            " older messages could not be loaded · scroll up "
        } else {
            " could not load older "
        };
        let label_width = width(label) as u16;
        if content.width > label_width + 1 {
            let rect = Rect::new(content.x + 1, content.y, label_width, 1);
            pills.push((rect, label, None));
        }
    }
    if app.timeline.loading_newer && content.width > 26 && (scroll == 0 || content.width > 38) {
        let label = " loading newer messages… ";
        let rect = Rect::new(content.x + 1, content.bottom() - 1, width(label) as u16, 1);
        pills.push((rect, label, None));
    }
    if scroll > 0 {
        let label = " ↓ newest ";
        let label_width = width(label) as u16;
        if content.width > label_width + 1 {
            let rect = Rect::new(
                content.right() - label_width - 1,
                content.bottom() - 1,
                label_width,
                1,
            );
            pills.push((rect, label, Some(HitId::Button(Button::JumpToNewest))));
        }
    }
    pills
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowCache {
    key,
    rows,
    wants,
    emote_wants,
    memo,
    colour_tries,
    anchor,
});

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowKey {
    room,
    messages,
    width,
    theme,
    revealed,
    images,
    previews,
    emotes,
    emote_pictures,
    notes,
    way_back,
    dates,
    big,
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::Graphics;
    use crate::model::demo_rooms;
    use crate::theme::DEFAULT_THEME;

    #[test]
    fn shields_are_marked_after_the_text() {
        let mut message = Message {
            body: "hello".into(),
            ..Message::default()
        };
        assert_eq!(marker(&message, false), []);
        message.shield = Some(Shield::UnverifiedDevice);
        message.edited = true;
        assert_eq!(
            marker(&message, false),
            [(
                "⚠ from an unverified device (edited)".to_owned(),
                Role::Error
            )]
        );
        // Said once for a run of messages from the same sender, not on every line.
        assert_eq!(
            marker(&message, true),
            [("(edited)".to_owned(), Role::Muted)]
        );
        // Not a warning, only a remark; and it shows up in the laid-out rows.
        message.shield = Some(Shield::NotEncrypted);
        message.edited = false;
        assert_eq!(
            marker(&message, false),
            [("not encrypted".to_owned(), Role::Muted)]
        );
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut room = demo_rooms().remove(0);
        room.messages = vec![message];
        let images = ImageStore::new(Graphics::halfblocks());
        let text: String = build_rows(&room, 60, &theme, None, &images)
            .iter()
            .map(|row| row.line.to_string())
            .collect();
        assert!(
            text.contains("hello") && text.contains("not encrypted"),
            "{text}"
        );
    }

    #[test]
    fn custom_emoji_reactions_show_their_shortcode_never_their_address() {
        use crate::matrix::{CustomEmoji, EmotePack};
        use crate::model::Reaction;
        let emotes = EmoteCatalog {
            packs: vec![EmotePack {
                id: "user".into(),
                name: "Mine".into(),
                emojis: vec![CustomEmoji {
                    shortcode: "blobcat".into(),
                    url: "mxc://example.org/blobcat".into(),
                    body: None,
                    pack_name: "Mine".into(),
                }],
                stickers: Vec::new(),
                ..EmotePack::default()
            }],
        };
        assert_eq!(reaction_label("👍", &emotes), "👍");
        assert_eq!(
            reaction_label("mxc://example.org/blobcat", &emotes),
            ":blobcat:"
        );
        assert_eq!(
            reaction_label(" MXC://example.org/other", &emotes),
            rich::EMOTICON_PLACEHOLDER
        );

        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut room = demo_rooms().remove(0);
        room.messages = vec![Message {
            body: "hello".into(),
            reactions: [
                "mxc://example.org/blobcat",
                "mxc://example.org/unknown",
                "🐀",
            ]
            .into_iter()
            .map(|key| Reaction {
                key: key.into(),
                count: 2,
                own: false,
                failed: false,
            })
            .collect(),
            ..Message::default()
        }];
        let images = ImageStore::new(Graphics::halfblocks());
        let view = EmoteView {
            catalog: &emotes,
            ignored: &BTreeSet::new(),
        };
        let text: String = build_layout(&room, 60, &theme, None, &images, None, &view)
            .rows
            .iter()
            .map(|row| row.line.to_string())
            .collect();
        assert!(text.contains(" :blobcat: 2 "), "{text}");
        assert!(text.contains(" :?: 2 "), "{text}");
        assert!(text.contains(" 🐀 2 "), "{text}");
        assert!(!text.contains("mxc"), "{text}");
    }

    const BLOB: &str = "mxc://example.org/blob";
    const PARTY: &str = "mxc://example.org/party";

    /// A message from `sender` with a custom emoji in its text (inside `<span>` and
    /// `</span>`, if given), and a reaction made with another.
    fn emoji_message(sender: &str, around: (&str, &str)) -> Message {
        use crate::model::Reaction;
        Message {
            body: "hi :blob: there".into(),
            html: Some(format!(
                "hi {}<img data-mx-emoticon src=\"{BLOB}\" alt=\":blob:\">{} there",
                around.0, around.1
            )),
            sender_id: Some(sender.into()),
            reactions: vec![Reaction {
                key: PARTY.into(),
                count: 2,
                own: false,
                failed: false,
            }],
            ..Message::default()
        }
    }

    fn emoji_layout(
        message: Message,
        images: &ImageStore,
        ignored: &BTreeSet<String>,
        revealed: Option<usize>,
    ) -> (Layout, String) {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut room = demo_rooms().remove(0);
        room.messages = vec![message];
        let view = EmoteView {
            catalog: &EmoteCatalog::default(),
            ignored,
        };
        let layout = build_layout(&room, 60, &theme, revealed, images, None, &view);
        let text = layout
            .rows
            .iter()
            .map(|row| row.line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        (layout, text)
    }

    /// Where pictures are painted: row, column and address.
    fn spots(layout: &Layout) -> Vec<(usize, u16, &str)> {
        layout
            .rows
            .iter()
            .enumerate()
            .flat_map(|(n, row)| row.emotes.iter().map(move |s| (n, s.col, s.url.as_str())))
            .collect()
    }

    #[test]
    fn custom_emoji_take_two_cells_once_their_picture_is_there() {
        use crate::images::testing::{decoded, kitty};
        let nobody = BTreeSet::new();
        let message = || emoji_message("@alice:example.org", ("", ""));
        let mut images = ImageStore::new(kitty());

        // Not there yet: their names, as before, and both are wanted.
        let (layout, text) = emoji_layout(message(), &images, &nobody, None);
        assert!(text.contains("  hi :blob: there"), "{text}");
        assert!(text.contains("   :?: 2 "), "{text}");
        assert_eq!(
            layout.emote_wants,
            [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
        );
        assert!(spots(&layout).is_empty());

        // There: two cells each, in the text and on the reaction, painted over.
        images.begin_frame();
        images.request_emotes([BLOB, PARTY]);
        images.on_emote(BLOB, Ok(decoded(64, 64)));
        images.on_emote(PARTY, Ok(decoded(64, 64)));
        let (layout, text) = emoji_layout(message(), &images, &nobody, None);
        let lines: Vec<&str> = text.lines().collect();
        let row = lines.iter().position(|l| l.contains("hi")).unwrap();
        let chips = lines.iter().position(|l| l.contains(" 2 ")).unwrap();
        assert_eq!(lines[row].trim_end(), "  hi    there");
        assert_eq!(lines[chips].trim_end(), "      2");
        assert_eq!(spots(&layout), [(row, 5, BLOB), (chips, 3, PARTY)]);
        assert!(!text.contains("blob") && !text.contains(":?:"), "{text}");

        // One that failed keeps its name.
        let mut failed = ImageStore::new(kitty());
        failed.begin_frame();
        failed.request_emotes([BLOB]);
        failed.on_emote(BLOB, Err("could not be loaded".into()));
        let (layout, text) = emoji_layout(message(), &failed, &nobody, None);
        assert!(text.contains("hi :blob: there"), "{text}");
        assert!(spots(&layout).is_empty());

        // Without kitty's protocol, or with pictures off: names, and nothing wanted.
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let images = ImageStore::new(graphics);
            let (layout, text) = emoji_layout(message(), &images, &nobody, None);
            assert!(text.contains("hi :blob: there"), "{text}");
            assert!(layout.emote_wants.is_empty());
            assert!(spots(&layout).is_empty());
        }
    }

    #[test]
    fn a_reaction_chip_too_wide_for_the_pane_shows_its_name_cut_short() {
        use crate::images::testing::{decoded, kitty};
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut images = ImageStore::new(kitty());
        images.begin_frame();
        images.request_emotes([PARTY]);
        images.on_emote(PARTY, Ok(decoded(64, 64)));
        let mut room = demo_rooms().remove(0);
        let mut message = emoji_message("@alice:example.org", ("", ""));
        message.reactions[0].count = 1_234_567_890;
        room.messages = vec![message];
        let nobody = BTreeSet::new();
        let view = EmoteView {
            catalog: &EmoteCatalog::default(),
            ignored: &nobody,
        };
        let chip = |layout: &Layout| -> (String, usize) {
            let row = layout
                .rows
                .iter()
                .find(|row| row.hits.iter().any(|hit| hit.2 == HitId::Reaction(0, 0)))
                .expect("a chip");
            (row.line.to_string(), row.emotes.len())
        };
        // Twelve columns for the chip; with the picture it would take fifteen.
        let (text, pictures) = chip(&build_layout(&room, 14, &theme, None, &images, None, &view));
        assert!(text.trim_start().starts_with(":?: 123"), "{text:?}");
        assert_eq!(pictures, 0);
        // With room enough, the picture.
        let (text, pictures) = chip(&build_layout(&room, 17, &theme, None, &images, None, &view));
        assert_eq!(text.trim(), "1234567890", "{text:?}");
        assert_eq!(pictures, 1);
    }

    #[test]
    fn hidden_messages_and_ignored_people_fetch_no_emoji_pictures() {
        use crate::images::testing::kitty;
        let images = ImageStore::new(kitty());
        let nobody = BTreeSet::new();
        let alice = "@alice:example.org";

        // Under a spoiler: only once the message is uncovered. The reaction is not
        // covered by it.
        let spoiler = || emoji_message(alice, ("<span data-mx-spoiler>", "</span>"));
        let (layout, text) = emoji_layout(spoiler(), &images, &nobody, None);
        assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
        assert!(!text.contains("blob"), "{text}");
        let (layout, _) = emoji_layout(spoiler(), &images, &nobody, Some(0));
        assert_eq!(
            layout.emote_wants,
            [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
        );

        // Under a spoiler inside a table cell: hidden until uncovered too.
        let table_spoiler = || {
            emoji_message(
                alice,
                (
                    "<table><tr><th>Note</th></tr><tr><td><span data-mx-spoiler>",
                    "</span></td></tr></table>",
                ),
            )
        };
        let (layout, text) = emoji_layout(table_spoiler(), &images, &nobody, None);
        assert_eq!(layout.emote_wants, [(0, PARTY.to_owned())]);
        assert!(!text.contains("blob"), "{text}");
        let (layout, _) = emoji_layout(table_spoiler(), &images, &nobody, Some(0));
        assert_eq!(
            layout.emote_wants,
            [(0, BLOB.to_owned()), (0, PARTY.to_owned())]
        );

        // Deleted, or not decrypted (its reactions are still there): nothing.
        for kind in [MsgKind::Redacted, MsgKind::Undecryptable] {
            let hidden = Message {
                kind,
                ..emoji_message(alice, ("", ""))
            };
            assert!(
                emoji_layout(hidden, &images, &nobody, None)
                    .0
                    .emote_wants
                    .is_empty(),
                "{kind:?}"
            );
        }

        // From someone ignored: nothing either.
        let ignored = BTreeSet::from([alice.to_owned()]);
        let (layout, _) = emoji_layout(emoji_message(alice, ("", "")), &images, &ignored, None);
        assert!(layout.emote_wants.is_empty());
    }

    /// A deleted message `by`, with `reason`.
    fn deleted(reason: &str, by: crate::model::DeletedBy) -> Message {
        Message {
            kind: MsgKind::Redacted,
            deleted: Some(crate::model::Deletion {
                reason: Some(reason.into()),
                by,
            }),
            ..by_bob("Message deleted")
        }
    }

    fn by_bob(body: &str) -> Message {
        by("@bob:example.org", "bob", body)
    }

    /// The reason and the name are someone else's text: a link, bold and code in them
    /// are shown as written, in one plain span: nothing to click, nothing bold, no
    /// link preview wanted.
    #[test]
    fn a_deletion_reason_is_drawn_as_it_is_written() {
        use crate::model::DeletedBy;
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let reason = "see [x](https://example.org), **b** and `c` <b>html</b>";
        let mut room = demo_rooms().remove(0);
        room.messages = vec![
            deleted(reason, DeletedBy::Sender),
            deleted(
                reason,
                DeletedBy::Other {
                    user_id: "@carol:example.org".into(),
                    name: "**carol** [me](https://example.org)".into(),
                },
            ),
        ];
        let view = PreviewView {
            store: &PreviewStore::default(),
            mode: LinkPreviews::All,
            encrypted: false,
            ignored: &BTreeSet::new(),
        };
        let emotes = EmoteView {
            catalog: &EmoteCatalog::default(),
            ignored: &BTreeSet::new(),
        };
        let layout = build_layout(&room, 140, &theme, None, &images, Some(&view), &emotes);
        assert!(layout.wants.is_empty(), "no link preview");
        let text: Vec<String> = layout.rows.iter().map(|row| row.line.to_string()).collect();
        assert!(
            text.contains(&format!("  Message deleted: {reason}")),
            "{text:#?}"
        );
        // The second in a run of bob's, after the dot.
        assert!(
            text.contains(&format!(
                "· Deleted by **carol** [me](https://example.org): {reason}"
            )),
            "{text:#?}"
        );
        let lines: Vec<&Row> = layout
            .rows
            .iter()
            .filter(|row| row.line.to_string().contains("eleted"))
            .collect();
        assert_eq!(lines.len(), 2);
        for row in lines {
            assert!(
                row.hits
                    .iter()
                    .all(|(_, _, hit)| !matches!(hit, HitId::Link(..))),
                "{row:?}"
            );
            // One span after the indent, in the muted look of a deleted message.
            assert_eq!(row.line.spans.len(), 2, "{row:?}");
            let style = row.line.spans[1].style;
            assert_eq!(style, theme.style(Role::ReplyQuote));
            assert!(!style.add_modifier.contains(Modifier::BOLD));
        }
    }

    /// A reason as long as one can be is cut to the width, and leaves room for the
    /// marker after it on the same row; where too little of the line would be left
    /// beside it, the marker gets a row of its own. Without a marker the line takes the
    /// whole width.
    /// However narrow the pane, a deleted message stays within its width: a line with
    /// a long reason, and an empty one (demo data) whose marker is wider than the body,
    /// which then goes on a row of its own, cut.
    #[test]
    fn a_deleted_message_fits_any_width() {
        use crate::model::DeletedBy;
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let marked = |message: Message| Message {
            saved: true,
            pinned: true,
            ..message
        };
        let empty = marked(Message {
            kind: MsgKind::Redacted,
            ..by_bob("")
        });
        let long = marked(deleted(
            &"y".repeat(crate::model::Deletion::REASON_MAX),
            DeletedBy::Us,
        ));
        let mut room = demo_rooms().remove(0);
        // The rows after the header.
        let message_rows = |room: &Room, max: usize| -> Vec<String> {
            let rows = build_rows(room, max, &theme, None, &images);
            let header = rows
                .iter()
                .position(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
                .unwrap();
            for row in &rows[header + 1..] {
                assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
            }
            rows[header + 1..]
                .iter()
                .map(|row| row.line.to_string())
                .collect()
        };
        for message in [empty, long] {
            room.messages = vec![message];
            for max in 6..=40 {
                message_rows(&room, max);
            }
        }
        // The empty line, then "(pinned) (saved)" (16 columns) cut to a body of 10.
        room.messages[0] = marked(Message {
            kind: MsgKind::Redacted,
            ..by_bob("")
        });
        assert_eq!(message_rows(&room, 12), ["  ", "  (pinned) …"]);
        // Wide enough: beside it.
        assert_eq!(message_rows(&room, 30), ["   (pinned) (saved)"]);
    }

    /// The ✕ of a reaction of ours that could not be sent is red on the chip's own
    /// background, not a hole in the chip.
    #[test]
    fn a_failed_reaction_chip_keeps_its_background() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let mut room = demo_rooms().remove(0);
        room.messages = vec![Message {
            body: "Ship it".into(),
            own: true,
            reactions: vec![crate::model::Reaction {
                key: "👍".into(),
                count: 1,
                own: true,
                failed: true,
            }],
            ..Message::default()
        }];
        let rows = build_rows(&room, 40, &theme, None, &images);
        let chip = rows
            .iter()
            .flat_map(|row| &row.line.spans)
            .find(|span| span.content == "✕")
            .expect("the chip's ✕");
        let own = theme.style(Role::ReactionOwn);
        assert_eq!(chip.style, own.patch(theme.style(Role::Error)));
        assert_eq!(chip.style.bg, own.bg);
        assert_eq!(chip.style.fg, theme.style(Role::Error).fg);
    }

    #[test]
    fn a_long_reason_keeps_the_marker_in_view() {
        use crate::model::DeletedBy;
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let reason = "y".repeat(crate::model::Deletion::REASON_MAX);
        let mut message = deleted(&reason, DeletedBy::Us);
        message.saved = true;
        message.pinned = true;
        // Our deletion of it could not be sent, besides.
        message.delete_error = Some(String::new());
        let mut room = demo_rooms().remove(0);
        room.messages = vec![message.clone()];
        // The rows after the day and the header.
        let message_rows = |room: &Room, max: usize| -> Vec<Row> {
            let rows = build_rows(room, max, &theme, None, &images);
            for row in &rows {
                assert!(row.line.width() <= max, "width {max}: {row:?}");
            }
            let header = rows
                .iter()
                .position(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
                .unwrap();
            rows[header + 1..].to_vec()
        };
        let text =
            |rows: &[Row]| -> Vec<String> { rows.iter().map(|row| row.line.to_string()).collect() };
        for max in [60, 120, 500] {
            let rows = message_rows(&room, max);
            // One row: the line, cut, with its marker.
            assert_eq!(rows.len(), 1, "width {max}: {:?}", text(&rows));
            let line = rows[0].line.to_string();
            assert!(line.starts_with("  Deleted by you: yyy"), "{line}");
            assert!(
                line.ends_with("y… (pinned) (saved) ✕ deletion not sent"),
                "{line}"
            );
            assert_eq!(rows[0].line.width(), max);
            assert_eq!(rows[0].msg, Some(0));
            // "✕ deletion not sent" in its own colour.
            let error = rows[0].line.spans.last().unwrap();
            assert_eq!(error.content, "✕ deletion not sent");
            assert_eq!(error.style, theme.style(Role::Error));
        }
        // Too narrow for both: the line, cut, then the marker on a row of its own.
        let rows = message_rows(&room, 44);
        assert_eq!(
            text(&rows),
            [
                "  Deleted by you: yyyyyyyyyyyyyyyyyyyyyyyyy…",
                "  (pinned) (saved) ✕ deletion not sent"
            ]
        );
        // No marker: the whole width for the line.
        room.messages[0].saved = false;
        room.messages[0].pinned = false;
        room.messages[0].delete_error = None;
        let rows = message_rows(&room, 40);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].line.width(), 40);
        assert!(rows[0].line.to_string().ends_with("y…"));
        // A short line and its marker side by side, uncut.
        let mut short = deleted("oops", DeletedBy::Sender);
        short.saved = true;
        room.messages = vec![short];
        let rows = message_rows(&room, 40);
        assert_eq!(text(&rows), ["  Message deleted: oops (saved)"]);
    }

    #[test]
    fn rows_fit_and_group_by_sender() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let room = &demo_rooms()[0];
        let images = ImageStore::new(Graphics::halfblocks());
        for max in [10, 20, 37, 80] {
            let rows = build_rows(room, max, &theme, None, &images);
            for row in &rows {
                assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
            }
            // Two consecutive messages by bob share one header.
            let headers = rows
                .iter()
                .filter(|r| r.line.spans.first().is_some_and(|s| s.content == "● "))
                .count();
            assert_eq!(headers, room.messages.len() - 1);
        }
    }

    /// A message by `sender`, a name, from the account `id`.
    fn by(id: &str, sender: &str, body: &str) -> Message {
        Message {
            id: body.into(),
            sender: sender.into(),
            sender_id: Some(id.into()),
            time: "12:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        }
    }

    /// The name each sender's header shows, and its colour.
    fn headers(rows: &[Row]) -> Vec<(String, Option<ratatui::style::Color>)> {
        rows.iter()
            .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
            .map(|row| {
                let name = &row.line.spans[1];
                (name.content.to_string(), name.style.fg)
            })
            .collect()
    }

    /// Two accounts on two servers with the same name (no display names: the first
    /// part of their ids, as the user's own two had) are two people: a header each,
    /// each in the colour of their id, a shield said again for the other.
    #[test]
    fn senders_who_share_a_name_are_told_apart() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let here = "@samuelsson:home1.test";
        let there = "@samuelsson:home2.test";
        // Coloured by their ids, which have two colours in this theme.
        assert_ne!(theme.user_color(here), theme.user_color(there));
        let (one, two) = (Some(theme.user_color(here)), Some(theme.user_color(there)));
        let mut room = demo_rooms().remove(0);
        for name in ["samuelsson", "Sammy"] {
            room.messages = vec![
                by(here, name, "from one"),
                by(here, name, "from one again"),
                by(there, name, "from the other"),
            ];
            let rows = build_rows(&room, 60, &theme, None, &images);
            assert_eq!(
                headers(&rows),
                [(name.to_owned(), one), (name.to_owned(), two)],
                "{name}"
            );
            // A sender mismatch puts ⚠ in warning colour on each sender's header,
            // never the long text after message bodies.
            for message in &mut room.messages {
                message.shield = Some(Shield::SenderMismatch);
            }
            let mismatch_rows = build_rows(&room, 60, &theme, None, &images);
            let text: Vec<String> = mismatch_rows
                .iter()
                .map(|row| row.line.to_string())
                .collect();
            let label = Shield::SenderMismatch.label();
            assert!(
                text.iter().all(|row| !row.contains(label)),
                "long label must not appear in timeline rows: {text:#?}"
            );
            let warn_style = theme.style(Role::Error);
            let warned: Vec<usize> = mismatch_rows
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    row.line.spans.first().is_some_and(|s| s.content == "● ")
                        && row
                            .line
                            .spans
                            .iter()
                            .any(|s| s.content == MISMATCH_MARK && s.style == warn_style)
                })
                .map(|(idx, _)| idx)
                .collect();
            assert_eq!(warned.len(), 2, "{text:#?}");
            let other = text.iter().position(|row| row.contains("from the other"));
            assert!(
                other.is_some_and(|other| warned[0] < warned[1] && warned[1] < other),
                "{text:#?}"
            );

            // The SDK says the name is ambiguous: each is named with their id, in a
            // header and in an action line.
            for message in &mut room.messages {
                message.sender_ambiguous = true;
            }
            room.messages[2].kind = MsgKind::Emote;
            let rows = build_rows(&room, 60, &theme, None, &images);
            assert_eq!(
                headers(&rows),
                [(format!("{name} (@samuelsson:home1.test)"), one)],
                "{name}"
            );
            let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
            let action =
                format!("{MISMATCH_MARK} * {name} (@samuelsson:home2.test) from the other");
            assert!(text.iter().any(|row| row.contains(&action)), "{text:#?}");
            // Narrower, the time goes first, then the name gives way before the id
            // does (while keeping room for " ⚠"); nothing is wider than the pane.
            for max in [10, 20, 30, 32, 40] {
                for row in build_rows(&room, max, &theme, None, &images) {
                    assert!(row.line.width() <= max, "{max}: {:?}", row.line);
                }
            }
            // At 30 cols with " ⚠" reserved (26 left for name), fit_name keeps the bare id;
            // at 32 cols (28 left), it keeps a shortened display name plus " (@id)".
            let tight = build_rows(&room, 30, &theme, None, &images);
            let (tight_header, _) = &headers(&tight)[0];
            assert_eq!(tight_header, "@samuelsson:home1.test");
            let narrow = build_rows(&room, 32, &theme, None, &images);
            let (header, _) = &headers(&narrow)[0];
            assert!(header.ends_with(" (@samuelsson:home1.test)"), "{header:?}");
        }

        // Someone whose name nobody else has is named as before, and two messages of
        // theirs have one header.
        room.messages = vec![
            by("@alice:example.org", "alice", "hi"),
            by("@alice:example.org", "alice", "again"),
        ];
        let rows = build_rows(&room, 60, &theme, None, &images);
        let alice = Some(theme.user_color("@alice:example.org"));
        assert_eq!(headers(&rows), [("alice".to_owned(), alice)]);
    }

    #[test]
    fn mismatch_mark_is_single_cell_without_vs16() {
        assert_eq!(MISMATCH_MARK, "\u{26a0}");
        assert!(!MISMATCH_MARK.contains('\u{fe0f}'));
        assert_eq!(width(MISMATCH_MARK), 1);
    }

    #[test]
    fn timeline_title_keeps_via_label_at_narrow_widths() {
        let signal = vec!["Signal".to_owned()];
        let both = vec!["Signal".to_owned(), "IRC".to_owned()];

        assert_eq!(timeline_title("@", "Alice", &[], false, 40), "@Alice");
        assert_eq!(timeline_title("#", "rust", &[], true, 40), "Thread · #rust");
        assert_eq!(
            timeline_title("@", "Alice", &signal, false, 40),
            "@Alice · via Signal"
        );
        assert_eq!(
            timeline_title("#", "ops", &both, false, 40),
            "#ops · via Signal, IRC"
        );
        assert_eq!(
            timeline_title("@", "Alice", &signal, true, 40),
            "Thread · @Alice · via Signal"
        );

        // Phone width: room name shortens first so " · via Signal" stays intact.
        let narrow = timeline_title("@", "A Very Long Contact Name", &signal, false, 24);
        assert!(narrow.ends_with(" · via Signal"), "{narrow:?}");
        assert!(narrow.starts_with('@'), "{narrow:?}");
        assert!(width(&narrow) <= 24, "{narrow:?}");

        // Narrow thread title still preserves " · via Signal".
        let narrow_thread = timeline_title("#", "engineering-updates", &signal, true, 30);
        assert!(narrow_thread.starts_with("Thread · #"), "{narrow_thread:?}");
        assert!(
            narrow_thread.ends_with(" · via Signal"),
            "{narrow_thread:?}"
        );
        assert!(width(&narrow_thread) <= 30, "{narrow_thread:?}");

        // Extremely small budget never exceeds max_width.
        for max in [0, 4, 8, 12] {
            let tiny = timeline_title("@", "Alice", &signal, false, max);
            assert!(width(&tiny) <= max, "{max}: {tiny:?}");
        }
    }

    #[test]
    fn sender_mismatch_splits_mixed_runs_stays_on_narrow_headers_and_marks_emotes() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let warn_style = theme.style(Role::Error);
        let images = ImageStore::new(Graphics::halfblocks());
        let alice = "@alice:example.org";

        let mut clean1 = by(alice, "Alice", "clean one");
        clean1.time = "12:00".into();
        let mut bad1 = by(alice, "Alice", "spoofed one");
        bad1.time = "12:01".into();
        bad1.shield = Some(Shield::SenderMismatch);
        let mut bad2 = by(alice, "Alice", "spoofed two");
        bad2.time = "12:02".into();
        bad2.shield = Some(Shield::SenderMismatch);
        let mut clean2 = by(alice, "Alice", "clean two");
        clean2.time = "12:03".into();

        // SenderMismatch never emits a trailing marker badge.
        assert_eq!(marker(&bad1, false), []);
        bad1.edited = true;
        assert_eq!(marker(&bad1, false), [("(edited)".to_owned(), Role::Muted)]);
        bad1.edited = false;

        let mut room = demo_rooms().remove(0);
        room.messages = vec![clean1, bad1, bad2, clean2];
        let rows = build_rows(&room, 60, &theme, None, &images);
        let hdrs: Vec<(String, bool)> = rows
            .iter()
            .filter(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
            .map(|row| {
                let has_warn = row
                    .line
                    .spans
                    .iter()
                    .any(|s| s.content == MISMATCH_MARK && s.style == warn_style);
                (row.line.spans[1].content.to_string(), has_warn)
            })
            .collect();
        // clean1 -> header without ⚠; [bad1, bad2] -> shared header with ⚠; clean2 -> clean header.
        assert_eq!(
            hdrs,
            vec![
                ("Alice".to_owned(), false),
                ("Alice".to_owned(), true),
                ("Alice".to_owned(), false),
            ]
        );
        for row in &rows {
            let line = row.line.to_string();
            if line.contains("spoofed") {
                assert!(!line.contains(MISMATCH_MARK), "body row had ⚠: {line:?}");
                assert!(
                    !line.contains(Shield::SenderMismatch.label()),
                    "body row had long label: {line:?}"
                );
            }
        }

        // Narrow header truncates the name and drops the timestamp so ⚠ stays visible.
        let mut long_sender = by(alice, "VeryLongDisplayNameHere", "hi");
        long_sender.time = "12:34".into();
        long_sender.shield = Some(Shield::SenderMismatch);
        room.messages = vec![long_sender];
        let narrow_rows = build_rows(&room, 14, &theme, None, &images);
        let header = narrow_rows
            .iter()
            .find(|row| row.line.spans.first().is_some_and(|s| s.content == "● "))
            .expect("header row");
        assert!(header.line.width() <= 14, "{:?}", header.line);
        assert!(
            header
                .line
                .spans
                .iter()
                .any(|s| s.content == MISMATCH_MARK && s.style == warn_style),
            "narrow header dropped ⚠: {:?}",
            header.line
        );
        assert!(!header.line.to_string().contains("12:34"));

        // Emote has no sender header row, so ⚠ precedes "* Alice" in warning colour.
        let mut emote = by(alice, "Alice", "waves");
        emote.kind = MsgKind::Emote;
        emote.shield = Some(Shield::SenderMismatch);
        room.messages = vec![emote];
        let emote_rows = build_rows(&room, 50, &theme, None, &images);
        let emote_row = emote_rows
            .iter()
            .find(|row| row.line.to_string().contains("waves"))
            .expect("emote row");
        assert!(
            emote_row.line.to_string().contains("⚠ * Alice waves"),
            "{:?}",
            emote_row.line
        );
        assert!(
            emote_row
                .line
                .spans
                .iter()
                .any(|s| s.content == MISMATCH_MARK && s.style == warn_style),
            "emote ⚠ missing error style: {:?}",
            emote_row.line
        );
    }

    #[test]
    fn thread_line_fits_any_width_and_is_one_click_target() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let mut room = demo_rooms().remove(0);
        room.messages[1].thread = Some(ThreadSummary {
            replies: 12,
            latest: Some(("carol".into(), "a long answer\nover two lines".into())),
            latest_sender: None,
            unread: true,
            demo_replies: Vec::new(),
        });
        for max in [3, 4, 9, 14, 20, 31, 80] {
            let rows = build_rows(&room, max, &theme, None, &images);
            let lines: Vec<&Row> = rows
                .iter()
                .filter(|row| row.hits.iter().any(|hit| hit.2 == HitId::Thread(1)))
                .collect();
            assert_eq!(lines.len(), 1, "width {max}");
            let row = lines[0];
            assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
            assert_eq!(row.msg, Some(1));
            let (start, end, _) = row.hits[0];
            assert_eq!((start as usize, end as usize), (2, row.line.width()));
        }
        let rows = build_rows(&room, 80, &theme, None, &images);
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        assert!(
            text.contains(
                &"  💬 12 replies · new · carol: a long answer over two lines".to_owned()
            ),
            "{text:?}"
        );
    }

    /// What a received sticker takes in the timeline: the rows of a small picture and
    /// no text; one line naming it when its picture cannot be read; and the line that
    /// stands for it where pictures are off.
    #[test]
    fn a_sticker_is_a_small_picture_or_one_line_that_names_it() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut room = demo_rooms().remove(0);
        let mut sticker = room.messages[0].clone();
        sticker.id = "sticker".into();
        sticker.html = None;
        sticker.file = None;
        sticker.body = "[sticker] Waving crab".to_owned();
        let mut image = crate::images::testing::remote_image("mxc://example.org/crab", None);
        image.name = "Waving crab".to_owned();
        image.sticker = true;
        sticker.image = Some(image.clone());
        room.messages = vec![sticker];
        let rows_of = |images: &ImageStore| {
            let rows = build_rows(&room, 80, &theme, None, images);
            let pictures = rows.iter().filter(|row| row.image.is_some()).count();
            let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
            (pictures, text)
        };
        let named = |text: &[String]| text.iter().any(|line| line.contains("Waving crab"));

        // Drawn, as coloured blocks or by the kitty protocol alike: the rows of a
        // sticker's box, a click on which opens it, and no line of text for it.
        for graphics in [Graphics::halfblocks(), crate::images::testing::kitty()] {
            let mut images = ImageStore::new(graphics);
            let (pictures, text) = rows_of(&images);
            assert_eq!(pictures, 7, "{text:?}");
            assert!(!named(&text), "{text:?}");
            // Once it is there, its own size is what counts.
            images.begin_frame();
            images.request(&image);
            images.on_loaded(
                &image.key,
                false,
                Ok(crate::images::testing::decoded(64, 64)),
            );
            let (pictures, text) = rows_of(&images);
            assert_eq!(pictures, 4, "{text:?}");
            assert!(!named(&text), "{text:?}");
        }

        // A picture that cannot be read: no rows are kept for it, one line says so.
        let mut images = ImageStore::new(Graphics::halfblocks());
        images.begin_frame();
        images.request(&image);
        images.on_loaded(
            &image.key,
            false,
            Err("not a picture this app can read".to_owned()),
        );
        let (pictures, text) = rows_of(&images);
        assert_eq!(pictures, 0);
        assert!(
            text.iter()
                .any(|line| line.contains("🖼  Waving crab — not a picture this app can read")),
            "{text:?}"
        );
        assert!(
            !text.iter().any(|line| line.contains("[sticker]")),
            "{text:?}"
        );

        // Pictures off: the line that stands for it.
        let (pictures, text) = rows_of(&ImageStore::new(Graphics::off()));
        assert_eq!(pictures, 0);
        assert!(
            text.iter()
                .any(|line| line.contains("[sticker] Waving crab")),
            "{text:?}"
        );
    }

    #[test]
    fn playable_media_and_location_rows() {
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::mxc_uri;

        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let mut room = demo_rooms().remove(0);

        let mut voice = room.messages[0].clone();
        voice.body = "🎤 note.ogg · 0:12 · 2 kB\n▁▃▆█".to_owned();
        voice.file = Some(crate::model::Attachment {
            key: "mxc://example.org/v".into(),
            name: "note.ogg".into(),
            size: Some(2000),
            kind: crate::model::MediaKind::Voice,
            source: Box::new(MediaSource::Plain(
                mxc_uri!("mxc://example.org/v").to_owned(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });

        let mut video = room.messages[0].clone();
        video.id = "vid".into();
        video.body = "🎞  clip.mp4 · 1:05 · 4 MB".to_owned();
        video.file = Some(crate::model::Attachment {
            key: "mxc://example.org/vid".into(),
            name: "clip.mp4".into(),
            size: Some(4_000_000),
            kind: crate::model::MediaKind::Video,
            source: Box::new(MediaSource::Plain(
                mxc_uri!("mxc://example.org/vid").to_owned(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        let thumb_key = "mxc://example.org/vthumb";
        video.image = Some(crate::images::testing::remote_image(
            thumb_key,
            Some((320, 180)),
        ));

        let mut loc = room.messages[0].clone();
        loc.id = "loc".into();
        loc.body = "📍 Big Ben · geo:51.5074,-0.1278".to_owned();

        room.messages = vec![voice, video, loc];
        for max in [12, 24, 60] {
            let rows = build_rows(&room, max, &theme, None, &images);
            for row in &rows {
                assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
            }
        }
        let rows = build_rows(&room, 60, &theme, None, &images);
        let text: Vec<String> = rows.iter().map(|r| r.line.to_string()).collect();
        assert!(
            text.iter()
                .any(|l| l.contains("▶ 🎤 note.ogg · 0:12 · 2 kB")),
            "{text:?}"
        );
        assert!(text.iter().any(|l| l.contains("▁▃▆█")), "{text:?}");
        // Video with thumbnail keeps BOTH thumbnail rows and the summary row.
        assert!(rows.iter().any(|r| r.source == 1 && r.image.is_some()));
        assert!(
            text.iter()
                .any(|l| l.contains("▶ 🎞  clip.mp4 · 1:05 · 4 MB")),
            "{text:?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.hits.iter().any(|h| h.2 == HitId::PlayMedia(0)))
        );
        assert!(
            rows.iter()
                .any(|r| r.hits.iter().any(|h| h.2 == HitId::Link(2, 0)))
        );
    }

    #[test]
    fn poll_rows_render_disclosed_undisclosed_and_ended_winners() {
        use crate::model::{PollAnswer, PollInfo};

        let open_undisclosed = Message {
            id: "$p1".into(),
            sender: "alice".into(),
            day: "Today".into(),
            time: "12:00".into(),
            body: "📊 Secret vote?".into(),
            poll: Some(PollInfo {
                question: "Secret vote?".into(),
                disclosed: false,
                max_selections: 2,
                answers: vec![
                    PollAnswer {
                        id: "a1".into(),
                        text: "Option A".into(),
                        votes: 4,
                        own: true,
                    },
                    PollAnswer {
                        id: "a2".into(),
                        text: "Option B".into(),
                        votes: 2,
                        own: false,
                    },
                ],
                total_voters: 5,
                ended: false,
                editable: false,
            }),
            ..Message::default()
        };
        let ended_disclosed = Message {
            id: "$p2".into(),
            sender: "bob".into(),
            day: "Today".into(),
            time: "12:05".into(),
            body: "📊 Best editor?".into(),
            poll: Some(PollInfo {
                question: "Best editor?".into(),
                disclosed: true,
                max_selections: 1,
                answers: vec![
                    PollAnswer {
                        id: "b1".into(),
                        text: "Helix".into(),
                        votes: 3,
                        own: false,
                    },
                    PollAnswer {
                        id: "b2".into(),
                        text: "Neovim".into(),
                        votes: 1,
                        own: true,
                    },
                ],
                total_voters: 4,
                ended: true,
                editable: false,
            }),
            ..Message::default()
        };
        let room = Room {
            messages: vec![open_undisclosed, ended_disclosed],
            ..Room::new("!r:example.org", "test", RoomKind::Room)
        };
        let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
        let images = ImageStore::new(crate::images::Graphics::off());
        let rows = build_rows(&room, 72, &theme, None, &images);

        let p1_text: Vec<String> = rows
            .iter()
            .filter(|r| r.source == 0)
            .map(|r| {
                r.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        // Open undisclosed poll marks own vote (`[✓]`), states `undisclosed · up to 2`,
        // and NEVER leaks vote counts, percentages, bars, or voter counts.
        assert!(p1_text.iter().any(|l| l.contains("📊 Secret vote?")));
        assert!(p1_text.iter().any(|l| l.contains("[✓] Option A")));
        assert!(p1_text.iter().any(|l| l.contains("[ ] Option B")));
        assert!(
            p1_text
                .iter()
                .any(|l| l.contains("undisclosed · up to 2 · results hidden until ended"))
        );
        for line in &p1_text {
            assert!(!line.contains('%'), "leaked pct in {line}");
            assert!(!line.contains('█'), "leaked bar in {line}");
            assert!(!line.contains("voter"), "leaked voters in {line}");
        }
        // Open poll answers are clickable.
        assert!(
            rows.iter()
                .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 0)))
        );
        assert!(
            rows.iter()
                .any(|r| r.hits.iter().any(|h| h.2 == HitId::PollAnswer(0, 1)))
        );

        let p2_text: Vec<String> = rows
            .iter()
            .filter(|r| r.source == 1)
            .map(|r| {
                r.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        // Ended disclosed poll shows counts, bars, winner star (`★`), and is not clickable.
        assert!(
            p2_text
                .iter()
                .any(|l| l.contains("Helix") && l.contains("3 (75%) ★"))
        );
        assert!(
            p2_text
                .iter()
                .any(|l| l.contains("● Neovim") && l.contains("1 (25%)"))
        );
        assert!(
            p2_text
                .iter()
                .any(|l| l.contains("ended · disclosed · single choice · 4 voters"))
        );
        assert!(!rows.iter().any(|r| {
            r.hits
                .iter()
                .any(|h| matches!(h.2, HitId::PollAnswer(1, _)))
        }));
    }

    /// Whether `row` starts with the dot of a further message of a run.
    fn dotted(row: &Row) -> bool {
        row.line
            .spans
            .first()
            .is_some_and(|span| span.content == DOT)
    }

    /// The rows of the message at `i`.
    fn rows_of(rows: &[Row], i: usize) -> Vec<&Row> {
        rows.iter().filter(|row| row.source == i).collect()
    }

    /// The creation line of a room that continues an older one leads back to it, at the
    /// top of the room, at any width; the creation line of any other room does not.
    #[test]
    fn a_room_that_continues_an_older_one_leads_back_at_its_top() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::off());
        let created = |continues: bool| Message {
            kind: MsgKind::System,
            continues,
            ..by("@alice:example.org", "alice", "alice created the room")
        };
        let room = Room {
            messages: vec![created(true), by("@alice:example.org", "alice", "hello")],
            lineage: crate::replaced::Lineage {
                predecessor: Some("!old:example.org".into()),
                ..crate::replaced::Lineage::default()
            },
            ..Room::new("!new:example.org", "test", RoomKind::Room)
        };
        for max in [12, 30, 80] {
            let rows = build_rows(&room, max, &theme, None, &images);
            let links: Vec<&Row> = rows
                .iter()
                .filter(|row| {
                    row.hits
                        .iter()
                        .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
                })
                .collect();
            assert_eq!(links.len(), 1, "width {max}");
            let link = links[0];
            assert_eq!(link.source, 0);
            assert!(
                link.line.to_string().starts_with("  ↖ Go to"),
                "width {max}"
            );
            assert!(width(&link.line.to_string()) <= max, "width {max}");
            let (start, end, _) = link.hits[0];
            assert_eq!(start, 2);
            assert!(usize::from(end) <= max, "width {max}");
        }
        let room = Room {
            messages: vec![created(false)],
            ..Room::new("!r:example.org", "test", RoomKind::Room)
        };
        let rows = build_rows(&room, 80, &theme, None, &images);
        assert!(rows.iter().all(|row| row.hits.is_empty()));
        // A creation naming an old room that the room's lineage does not have (it named
        // the room itself, say): no way back to click.
        let room = Room {
            messages: vec![created(true)],
            ..Room::new("!r:example.org", "test", RoomKind::Room)
        };
        let rows = build_rows(&room, 80, &theme, None, &images);
        assert!(rows.iter().all(|row| row.hits.is_empty()));
    }

    /// The way back follows the room's lineage when it comes after the timeline was
    /// laid out: the rows kept from before are not taken as they were.
    #[test]
    fn the_way_back_shows_once_the_room_is_known_to_continue_an_older_one() {
        let mut app = crate::app::App::demo();
        let open = app.open_index().expect("a room is open");
        app.rooms[open].messages.insert(
            0,
            Message {
                kind: MsgKind::System,
                continues: true,
                ..by("@alice:example.org", "alice", "alice created the room")
            },
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert!(app.row_cache.as_ref().is_some_and(|cache| {
            !cache.rows.iter().any(|row| {
                row.hits
                    .iter()
                    .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
            })
        }));
        app.rooms[open].lineage.predecessor = Some("!old:example.org".into());
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert!(app.row_cache.as_ref().is_some_and(|cache| {
            cache.rows.iter().any(|row| {
                row.hits
                    .iter()
                    .any(|hit| hit.2 == HitId::Do(Action::GoToOldRoom))
            })
        }));
    }

    /// The banner of a replaced room keeps its button at any width, the text where
    /// there is room for it; with no room named, the text alone and nothing to click.
    #[test]
    fn the_banner_of_a_replaced_room_keeps_its_button_at_any_width() {
        use crate::ui::hit::HitMap;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let text = " This room continues in a new room";
        for (cols, text_shown) in [(80, true), (30, true), (20, false), (10, false)] {
            let mut terminal = Terminal::new(TestBackend::new(cols, 1)).unwrap();
            let mut hits = HitMap::default();
            terminal
                .draw(|frame| {
                    let rect = Rect::new(0, 0, cols, 1);
                    draw_replaced_banner(frame, &mut hits, &theme, rect, text, true);
                })
                .unwrap();
            let shown = format!("{}", terminal.backend());
            let button = hits
                .rect_of(HitId::Do(Action::GoToNewRoom))
                .unwrap_or_else(|| panic!("width {cols}: {shown}"));
            assert!(button.right() <= cols, "width {cols}");
            assert!(shown.contains(" Go to"), "width {cols}: {shown}");
            assert_eq!(
                shown.contains("This room"),
                text_shown,
                "width {cols}: {shown}"
            );
        }
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                let rect = Rect::new(0, 0, 40, 1);
                draw_replaced_banner(
                    frame,
                    &mut hits,
                    &theme,
                    rect,
                    " This room was closed",
                    false,
                );
            })
            .unwrap();
        assert!(format!("{}", terminal.backend()).contains("This room was closed"));
        assert!(hits.rect_of(HitId::Do(Action::GoToNewRoom)).is_none());
    }

    #[test]
    fn the_dot_is_as_wide_as_the_indent() {
        // Nothing moves: what follows the dot starts where it starts after the indent.
        assert_eq!(width(DOT), INDENT.len());
        assert!(DOT.starts_with('·'));
    }

    /// Several messages of one person in a row: the first under its header, each
    /// further one with a dot in place of the indent of its first line, in the muted
    /// colour of the header's time; the rows a long line is wrapped onto keep the
    /// indent. At any width, nothing gets wider than the pane.
    #[test]
    fn further_messages_of_a_run_start_with_a_dot_on_their_first_line_only() {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let mut room = demo_rooms().remove(0);
        let alice = "@alice:example.org";
        room.messages = vec![
            by(alice, "alice", "one"),
            by(alice, "alice", "two"),
            by(
                alice,
                "alice",
                "three, which is long enough to be wrapped onto more rows than one",
            ),
        ];
        let rows = build_rows(&room, 30, &theme, None, &images);
        let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        assert_eq!(
            text,
            [
                "─────────── Today ────────────",
                "● alice  12:00",
                "  one",
                "· two",
                "· three, which is long enough",
                "  to be wrapped onto more rows",
                "  than one",
            ]
        );
        let dot = rows[3].line.spans[0].style;
        assert_eq!(
            dot,
            Style {
                fg: theme.style(Role::Timestamp).fg,
                ..Style::new()
            },
            "the colour of the header's time, and no background over a selection's"
        );
        assert!(dot.fg.is_some());
        for max in [3, 4, 10, 20, 37, 80] {
            let rows = build_rows(&room, max, &theme, None, &images);
            for row in &rows {
                assert!(row.line.width() <= max, "width {max}: {:?}", row.line);
            }
            for (i, dots) in [(0, 0), (1, 1), (2, 1)] {
                let of = rows_of(&rows, i);
                assert_eq!(of.iter().filter(|row| dotted(row)).count(), dots, "{max}");
                if dots == 1 {
                    assert!(dotted(of[0]), "width {max}: on the first line");
                }
            }
        }
    }

    /// Whatever a further message's first line shows (the quote it replies to, a
    /// picture's top row, a poll's question, a file, a deleted or undecryptable
    /// message, an edited one, one with a thread), the dot is in front of it; a reaction
    /// row between two messages of a run changes nothing. An action line (`/me`) names
    /// its sender itself and stands alone: no dot, and a header again after it. So do
    /// the "new" line, a day divider and a line of the room's (a join, say).
    #[test]
    fn the_dot_marks_every_kind_of_further_message_and_nothing_else() {
        use crate::model::{PollAnswer, PollInfo, Reaction};
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut images = ImageStore::new(Graphics::halfblocks());
        let picture = crate::images::testing::remote_image("mxc://example.org/cat", None);
        images.begin_frame();
        images.request(&picture);
        images.on_loaded(
            &picture.key,
            false,
            Ok(crate::images::testing::decoded(64, 32)),
        );
        let alice = "@alice:example.org";
        let said = |body: &str| by(alice, "alice", body);
        let mut room = demo_rooms().remove(0);
        room.messages = vec![
            // 0: the first of the run, with reactions under it.
            Message {
                reactions: vec![Reaction {
                    key: "👍".into(),
                    count: 2,
                    own: false,
                    failed: false,
                }],
                ..said("first")
            },
            // 1: after the reaction row, still the same run.
            said("after the reactions"),
            // 2: a reply: the dot goes in front of the quote.
            Message {
                reply_to: Some(("carol".into(), "what carol said".into())),
                ..said("a reply")
            },
            // 3: a picture: the dot is left of its top row.
            Message {
                image: Some(picture.clone()),
                ..said("cat.png")
            },
            // 4, 5: deleted, and not decrypted.
            Message {
                kind: MsgKind::Redacted,
                ..said("Message deleted")
            },
            Message {
                kind: MsgKind::Undecryptable,
                ..said("Unable to decrypt")
            },
            // 6: edited, with a thread under it.
            Message {
                edited: true,
                thread: Some(ThreadSummary {
                    replies: 2,
                    ..ThreadSummary::default()
                }),
                ..said("edited, with a thread")
            },
            // 7: a poll: the dot is in front of its question.
            Message {
                poll: Some(PollInfo {
                    question: "Lunch?".into(),
                    disclosed: true,
                    max_selections: 1,
                    answers: vec![PollAnswer {
                        id: "a".into(),
                        text: "Yes".into(),
                        votes: 0,
                        own: false,
                    }],
                    total_voters: 0,
                    ended: false,
                    editable: false,
                }),
                ..said("📊 Lunch?")
            },
            // 8: an action line: no dot; 9: a header again after it.
            Message {
                kind: MsgKind::Emote,
                ..said("waves")
            },
            said("after the action"),
            // 10: a dot again.
            said("on and on"),
            // 11: the "new" line; 12: a header again, 13: a dot.
            Message {
                kind: MsgKind::ReadMarker,
                ..Message::default()
            },
            said("after the new line"),
            said("and on"),
            // 14: a line of the room's; 15: a header again.
            Message {
                kind: MsgKind::System,
                ..by("", "", "bob joined")
            },
            said("after bob joined"),
            // 16: another day; 17: a dot.
            Message {
                day: "Tomorrow".into(),
                ..said("the next day")
            },
            Message {
                day: "Tomorrow".into(),
                ..said("again")
            },
            // 18: someone else; 19: a dot.
            by("@bob:example.org", "bob", "bob speaks"),
            by("@bob:example.org", "bob", "bob again"),
        ];
        let further = [1, 2, 3, 4, 5, 6, 7, 10, 13, 17, 19];
        for max in [12, 30, 80] {
            let rows = build_rows(&room, max, &theme, None, &images);
            let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
            for i in 0..room.messages.len() {
                let of = rows_of(&rows, i);
                let dots = of.iter().filter(|row| dotted(row)).count();
                if further.contains(&i) {
                    assert_eq!(dots, 1, "width {max}, message {i}: {text:#?}");
                    assert!(dotted(of[0]), "width {max}, message {i}: {text:#?}");
                } else {
                    assert_eq!(dots, 0, "width {max}, message {i}: {text:#?}");
                }
            }
            // What the dot goes in front of (the action line has an empty row before it).
            let first = |i: usize| {
                let row = rows.iter().find(|row| row.msg == Some(i));
                row.map(|row| row.line.to_string()).unwrap_or_default()
            };
            assert!(first(2).starts_with("· ┃ carol: "), "{text:#?}");
            assert!(first(7).starts_with("· 📊 "), "{text:#?}");
            assert!(first(8).starts_with("  * alice"), "{text:#?}");
            let top = rows_of(&rows, 3)[0];
            assert_eq!(top.image.map(|slot| slot.row), Some(0), "{text:#?}");
            assert_eq!(top.line.to_string(), "· ");
            // The thread's line and the reaction row keep the indent.
            let thread = rows_of(&rows, 6)
                .into_iter()
                .find(|row| row.hits.iter().any(|hit| hit.2 == HitId::Thread(6)));
            assert!(thread.is_some_and(|row| !dotted(row)), "{text:#?}");
        }
    }

    /// A voice message that is a further one of a run: its first line is drawn over
    /// while it loads or plays, and the dot stays.
    #[test]
    fn a_further_voice_message_keeps_its_dot_while_it_plays() {
        use crate::app::AudioView;
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::mxc_uri;
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let mut images = ImageStore::new(Graphics::halfblocks());
        let alice = "@alice:example.org";
        let mut voice = by(alice, "alice", "🎤 note.ogg · 0:12 · 2 kB");
        voice.file = Some(crate::model::Attachment {
            key: "mxc://example.org/v".into(),
            name: "note.ogg".into(),
            size: Some(2000),
            kind: crate::model::MediaKind::Voice,
            source: Box::new(MediaSource::Plain(
                mxc_uri!("mxc://example.org/v").to_owned(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        let mut room = demo_rooms().remove(0);
        room.messages = vec![by(alice, "alice", "listen"), voice];
        let rows = build_rows(&room, 60, &theme, None, &images);
        let head = rows_of(&rows, 1)[0];
        assert!(dotted(head), "{:?}", head.line);
        let part = head.audio.expect("the first line of a sound");
        assert!(part.dot);
        for view in [
            AudioView::Loading,
            AudioView::Playing {
                position: std::time::Duration::from_secs(3),
                length: Some(std::time::Duration::from_secs(12)),
                paused: false,
            },
        ] {
            let (line, _) = sound_row(
                part,
                view,
                None,
                &room.messages[1],
                (58, 60),
                &theme,
                &mut images,
            )
            .expect("drawn over");
            assert!(line.to_string().starts_with("· ■ "), "{line:?}");
        }
        // The first message's rows have no part of a sound, and no dot.
        assert!(rows_of(&rows, 0).iter().all(|row| !dotted(row)));
    }

    #[test]
    fn format_call_banner_uses_singular_and_plural() {
        assert_eq!(format_call_banner(1), "call in progress · 1 person");
        assert_eq!(format_call_banner(2), "call in progress · 2 people");
        assert_eq!(format_call_banner(5), "call in progress · 5 people");
    }

    /// The demo's open room, replaced by its "design" room (which it is in), where
    /// Bob's identity changed too: a banner about the room and one about him.
    fn replaced_and_warned() -> crate::app::App {
        let mut app = crate::app::App::demo();
        let open = app.open_index().expect("a room is open");
        assert_ne!(app.rooms[open].id, "design");
        app.rooms[open].lineage = crate::replaced::Lineage {
            tombstoned: true,
            successor: Some("design".into()),
            reason: Some("This room has been replaced".into()),
            ..crate::replaced::Lineage::default()
        };
        let watch = app.identities.watch(app.rooms[open].id.clone());
        app.identities.listed(
            watch,
            vec![crate::identity::ChangedPerson::new(
                "@bob:example.org".into(),
                Some("Bob"),
                false,
                crate::identity::Warning::Changed,
            )],
            1,
        );
        app
    }

    /// The button of the banner about them.
    fn accepts(app: &crate::app::App) -> HitId {
        let number = app.identities.people[0].number;
        HitId::Do(Action::Identity(crate::identity::Click::Resolve(number)))
    }

    /// The text of row `y` of the buffer, columns `from..to`.
    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, from: u16, to: u16) -> String {
        (from..to)
            .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
            .collect()
    }

    /// A row's spans were drawn by ratatui's `Line`, which moves on by `Span::width`:
    /// after "لا" (two cells drawn, one column by that count) a link began a column
    /// early, over the space before it and left of where its clicks were taken (found
    /// in review).
    #[test]
    fn a_link_after_arabic_text_is_drawn_where_it_is_clicked() {
        let mut app = crate::app::App::demo();
        let open = app.open_index().expect("a room is open");
        let messages = &mut app.rooms[open].messages;
        messages.push(by(
            "@alice:example.org",
            "alice",
            "لا لا https://example.com/x and on",
        ));
        let msg = messages.len() - 1;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let link = app
            .hits
            .rect_of(HitId::Link(msg, 0))
            .expect("the link's place");
        let buffer = terminal.backend().buffer().clone();
        assert_eq!(
            row_text(&buffer, link.y, link.x, link.x + link.width),
            "https://example.com/x"
        );
        let before = row_text(&buffer, link.y, 0, link.x);
        assert!(before.ends_with("لا لا "), "{before:?}");
        let after = row_text(&buffer, link.y, link.x + link.width, 80);
        assert!(after.starts_with(" and on"), "{after:?}");
    }

    /// Both banners at the top of the chat, the room's first, each on its own row and
    /// each with its own button; the messages go on below them.
    #[test]
    fn an_old_room_where_an_identity_changed_shows_both_banners_80x24() {
        let mut app = replaced_and_warned();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let go = app
            .hits
            .rect_of(HitId::Do(Action::GoToNewRoom))
            .expect("the replaced room's button");
        let accept = app
            .hits
            .rect_of(accepts(&app))
            .expect("the identity banner's button");
        assert_eq!(accept.y, go.y + 1, "{go:?} {accept:?}");
        // Each button is on top where it is drawn: a click there is its own.
        assert_eq!(
            app.hits.at(go.x, go.y),
            Some(HitId::Do(Action::GoToNewRoom))
        );
        assert_eq!(app.hits.at(accept.x, accept.y), Some(accepts(&app)));
        let buffer = terminal.backend().buffer().clone();
        let room_row = row_text(&buffer, go.y, 0, 80);
        let person_row = row_text(&buffer, accept.y, 0, 80);
        assert!(
            room_row.contains("This room continues in design"),
            "{room_row}"
        );
        assert!(
            person_row.contains("⚠ Bob's identity changed"),
            "{person_row}"
        );
        // The identity banner's words list the people, below the room's banner.
        let words = app
            .hits
            .rect_of(HitId::Do(Action::IdentityChanges))
            .expect("the identity banner's words");
        assert_eq!(words.y, accept.y);
        // The newest message is still there, below both.
        let newest = (accept.y + 1..24)
            .find(|&y| row_text(&buffer, y, 0, 80).contains("Shipping a TUI client"))
            .expect("the messages are drawn below the banners");
        assert!(newest > accept.y);
        insta::assert_snapshot!(format!("{}", terminal.backend()));
    }

    /// A chat too low for everything: what fits is drawn, the room's banner first, the
    /// identity banner on the next row (the last, where there is no more), a message
    /// row after them where there is one; nothing panics.
    #[test]
    fn a_low_chat_with_both_banners_draws_what_fits() {
        // Chats of no rows up to five: one, two and three rows among them.
        for height in 1..=7u16 {
            let mut app = replaced_and_warned();
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, height)).unwrap();
            terminal
                .draw(|f| draw(f, &mut app, f.area(), None))
                .unwrap();
            // The pane's border takes a row above and one below.
            let inner = height.saturating_sub(2);
            let go = app.hits.rect_of(HitId::Do(Action::GoToNewRoom));
            let accept = app.hits.rect_of(accepts(&app));
            assert_eq!(go.map(|rect| rect.y), (inner >= 1).then_some(1), "{height}");
            assert_eq!(
                accept.map(|rect| rect.y),
                (inner >= 2).then_some(2),
                "{height}"
            );
            if inner >= 3 {
                // The newest message's last line, on the last row (the scrollbar's
                // column aside).
                let buffer = terminal.backend().buffer();
                let below = row_text(buffer, height - 2, 1, 58);
                assert!(!below.trim().is_empty(), "{height}: {below:?}");
            }
        }
    }

    // ----- dates beside the times ---------------------------------------------------

    /// Today in the tests of dates: a Wednesday.
    const TODAY: jiff::civil::Date = jiff::civil::Date::constant(2026, 12, 16);

    /// A message of `sender`'s at `time` on `date`; its day told apart as the worker
    /// tells it, on `TODAY`.
    fn dated(sender: &str, time: &str, date: jiff::civil::Date, body: &str) -> Message {
        Message {
            time: time.into(),
            day: crate::dates::day_line(date, TODAY),
            date: Some(date),
            ..by(&format!("@{sender}:example.org"), sender, body)
        }
    }

    /// The text of each row of `room`, laid out `width` wide with `dates`.
    fn dated_rows(room: &Room, width: usize, dates: Dates) -> Vec<String> {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let images = ImageStore::new(Graphics::halfblocks());
        let emotes = EmoteView {
            catalog: &EmoteCatalog::default(),
            ignored: &BTreeSet::new(),
        };
        let lay = Lay::new(width, &theme, None, &images, None, &emotes).with_dates(dates);
        lay_all(room, &lay)
            .rows
            .iter()
            .map(|row| row.line.to_string())
            .collect()
    }

    fn on(today: jiff::civil::Date, style: crate::dates::DateStyle) -> Dates {
        Dates { style, today }
    }

    /// The four kinds of day: today, yesterday, this year, and a year ago or longer.
    fn four_days() -> Room {
        let mut room = demo_rooms().remove(0);
        room.messages = vec![
            dated(
                "alice",
                "09:30",
                jiff::civil::date(2025, 12, 16),
                "a year ago",
            ),
            dated("bob", "18:05", jiff::civil::date(2026, 11, 3), "last month"),
            dated(
                "carol",
                "21:10",
                jiff::civil::date(2026, 12, 15),
                "yesterday",
            ),
            dated("dave", "08:00", TODAY, "this morning"),
        ];
        room
    }

    /// The header rows (`● name …`) among `rows`.
    fn header_rows(rows: &[String]) -> Vec<&str> {
        rows.iter()
            .map(String::as_str)
            .filter(|row| row.starts_with("● "))
            .collect()
    }

    #[test]
    fn headers_of_earlier_days_show_the_date_and_todays_the_time_only() {
        use crate::dates::DateStyle;
        let rows = dated_rows(&four_days(), 60, on(TODAY, DateStyle::DayMonth));
        assert_eq!(
            header_rows(&rows),
            [
                // Twelve months back: the year, in four digits.
                "● alice  09:30 - 16 Dec 2025",
                "● bob  18:05 - 3 Nov",
                // Yesterday is a date too, not "Yesterday".
                "● carol  21:10 - 15 Dec",
                "● dave  08:00",
            ],
            "{rows:#?}"
        );
        // The day lines are as they were.
        for day in [
            " Tue 16 Dec 2025 ",
            " Tue 3 Nov 2026 ",
            " Yesterday ",
            " Today ",
        ] {
            assert!(
                rows.iter()
                    .any(|row| row.starts_with('─') && row.contains(day)),
                "{day}: {rows:#?}"
            );
        }
    }

    /// The worker names a message's day on its own day, and names it again only when
    /// the room changes: after midnight its words can be a day behind, and two
    /// messages can share words but not a day, or a day but not words. Days are told
    /// apart by their dates.
    #[test]
    fn days_are_told_apart_by_their_dates_not_by_the_workers_words() {
        use crate::dates::DateStyle;
        let yesterday = TODAY.yesterday().unwrap();
        // Named before midnight: "Today", though it is yesterday's now.
        let mut evening = dated("alice", "23:50", yesterday, "good night");
        evening.day = "Today".into();
        let mut late = dated("alice", "23:55", yesterday, "really");
        late.day = "Yesterday".into();
        let morning = dated("alice", "00:10", TODAY, "good morning");
        assert_eq!(morning.day, "Today");
        let mut room = demo_rooms().remove(0);
        room.messages = vec![evening, late, morning];
        let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
        let lines: Vec<&str> = rows
            .iter()
            .map(String::as_str)
            .filter(|row| row.starts_with('─'))
            .collect();
        assert_eq!(lines.len(), 2, "{rows:#?}");
        assert!(lines[0].contains(" Yesterday "), "{rows:#?}");
        assert!(lines[1].contains(" Today "), "{rows:#?}");
        // One header for the two of yesterday, one for this morning's.
        assert_eq!(
            header_rows(&rows),
            ["● alice  23:50 - 15 Dec", "● alice  00:10"],
            "{rows:#?}"
        );
    }

    /// Ours, waiting to go out (offline, say) since before midnight: the SDK dates it
    /// when it was written, so it shows the time only that day, and the date once the
    /// day is over; once sent, it is dated when it went out (see the reuse test).
    #[test]
    fn a_message_waiting_to_go_out_over_midnight_is_dated_when_it_was_written() {
        use crate::dates::DateStyle;
        use crate::model::ItemRef;
        let tomorrow = TODAY.tomorrow().unwrap();
        let mut echo = dated("alice", "23:59", TODAY, "sent offline");
        echo.state = SendState::Sending;
        echo.item = Some(ItemRef::Transaction("t1".into()));
        let mut room = demo_rooms().remove(0);
        room.messages = vec![echo];
        let line = |rows: &[String]| {
            rows.iter()
                .find(|row| row.starts_with('─'))
                .cloned()
                .unwrap_or_default()
        };
        let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
        assert_eq!(header_rows(&rows), ["● alice  23:59"], "{rows:#?}");
        assert!(line(&rows).contains(" Today "), "{rows:#?}");
        let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
        assert_eq!(header_rows(&rows), ["● alice  23:59 - 16 Dec"], "{rows:#?}");
        assert!(line(&rows).contains(" Yesterday "), "{rows:#?}");
        // Sent at five past: the sent message takes its place.
        let mut sent = dated("alice", "00:05", tomorrow, "sent offline");
        sent.item = Some(ItemRef::Event("$sent".into()));
        room.messages = vec![sent];
        let rows = dated_rows(&room, 60, on(tomorrow, DateStyle::DayMonth));
        assert_eq!(header_rows(&rows), ["● alice  00:05"], "{rows:#?}");
        assert!(line(&rows).contains(" Today "), "{rows:#?}");
    }

    /// agy's L1: without a time, the date stands alone (no dash), and with neither
    /// nothing follows the name.
    #[test]
    fn a_header_without_a_time_has_its_date_alone_or_nothing_after_the_name() {
        use crate::dates::DateStyle;
        let yesterday = TODAY.yesterday().unwrap();
        let mut room = demo_rooms().remove(0);
        room.messages = vec![dated("alice", "", yesterday, "timeless")];
        let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
        assert_eq!(header_rows(&rows), ["● alice  15 Dec"], "{rows:#?}");
        room.messages[0].date = None;
        let rows = dated_rows(&room, 60, on(TODAY, DateStyle::DayMonth));
        assert_eq!(header_rows(&rows), ["● alice"], "{rows:#?}");
    }

    #[test]
    fn each_date_style_writes_the_headers_its_own_way() {
        use crate::dates::DateStyle;
        let room = four_days();
        let headers = |style| {
            let rows = dated_rows(&room, 60, on(TODAY, style));
            header_rows(&rows)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            headers(DateStyle::Off),
            [
                "● alice  09:30",
                "● bob  18:05",
                "● carol  21:10",
                "● dave  08:00"
            ]
        );
        assert_eq!(
            headers(DateStyle::Dotted),
            [
                "● alice  09:30 - 16.12.25",
                "● bob  18:05 - 03.11.26",
                "● carol  21:10 - 15.12.26",
                "● dave  08:00"
            ]
        );
        assert_eq!(
            headers(DateStyle::Iso),
            [
                "● alice  09:30 - 2025-12-16",
                "● bob  18:05 - 2026-11-03",
                "● carol  21:10 - 2026-12-15",
                "● dave  08:00"
            ]
        );
        assert_eq!(
            headers(DateStyle::Us),
            [
                "● alice  09:30 - 12/16/25",
                "● bob  18:05 - 11/03/26",
                "● carol  21:10 - 12/15/26",
                "● dave  08:00"
            ]
        );
        // The day lines do not follow the style.
        let rows = dated_rows(&room, 60, on(TODAY, DateStyle::Iso));
        assert!(rows.iter().any(|row| row.contains(" Tue 3 Nov 2026 ")));
    }

    #[test]
    fn a_narrow_row_drops_the_date_before_the_time() {
        use crate::dates::DateStyle;
        let mut room = demo_rooms().remove(0);
        room.messages = vec![dated(
            "alice",
            "09:30",
            jiff::civil::date(2025, 12, 16),
            "a year ago",
        )];
        // "● alice  09:30 - 16 Dec 2025" is 28 columns, "● alice  09:30" 14, and
        // "● alice" 7: the date goes first, then the time, never a part of either.
        for cols in 7..=40 {
            let rows = dated_rows(&room, cols, on(TODAY, DateStyle::DayMonth));
            let header = header_rows(&rows)[0];
            assert!(width(header) <= cols, "{cols}: {header:?}");
            let expected = match cols {
                28.. => "● alice  09:30 - 16 Dec 2025",
                14..28 => "● alice  09:30",
                _ => "● alice",
            };
            assert_eq!(header, expected, "{cols}");
        }
    }

    /// The text of the header row of `sender` on the screen, from its dot to the
    /// chat's border.
    fn header_on_screen(buffer: &ratatui::buffer::Buffer, sender: &str) -> String {
        let area = buffer.area;
        (0..area.height)
            .map(|y| row_text(buffer, y, 0, area.width))
            .find_map(|row| {
                let at = row.find(&format!("● {sender}"))?;
                let rest = &row[at..];
                let inside = rest.split(['│', '┃', '║']).next().unwrap_or(rest);
                Some(inside.trim_end().to_owned())
            })
            .unwrap_or_else(|| panic!("no header of {sender}"))
    }

    fn screen(app: &mut crate::app::App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The demo with its open room holding `messages`, on a clock that says `today`.
    fn dated_app(today: jiff::civil::Date, messages: Vec<Message>) -> crate::app::App {
        let mut app = crate::app::App::demo();
        app.date_clock = crate::dates::Clock::Fixed(today);
        app.on_tick();
        let open = app.open_index().expect("a room is open");
        app.rooms[open].messages = messages;
        app.timeline_rev += 1;
        app
    }

    /// agy's note on `matrix/rooms/reuse.rs`: a message of today's is one of yesterday's
    /// at midnight, with no new message and no restart; its day line says so too,
    /// whatever the worker labelled it with the day before.
    #[test]
    fn at_midnight_todays_messages_get_their_date_without_a_restart() {
        let mut app = dated_app(TODAY, vec![dated("alice", "23:50", TODAY, "good night")]);
        let before = screen(&mut app, 80, 24);
        assert_eq!(header_on_screen(&before, "alice"), "● alice  23:50");
        let rows: Vec<String> = (0..24).map(|y| row_text(&before, y, 0, 80)).collect();
        assert!(
            rows.iter().any(|row| row.contains("─ Today ─")),
            "{rows:#?}"
        );

        // The clock goes on; the tick sees the new day and asks for a frame.
        app.date_clock = crate::dates::Clock::Fixed(TODAY.tomorrow().unwrap());
        app.take_dirty();
        app.on_tick();
        assert!(app.take_dirty(), "a new day is drawn");
        app.on_tick();
        assert!(!app.take_dirty(), "only once");
        let after = screen(&mut app, 80, 24);
        assert_eq!(header_on_screen(&after, "alice"), "● alice  23:50 - 16 Dec");
        let rows: Vec<String> = (0..24).map(|y| row_text(&after, y, 0, 80)).collect();
        assert!(
            rows.iter().any(|row| row.contains("─ Yesterday ─")),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|row| row.contains(" Today ")), "{rows:#?}");
    }

    /// At 80x24 the date fits beside a long name; in a narrower window the date goes
    /// and the time stays; narrower still, the name alone.
    #[test]
    fn the_date_goes_first_in_a_narrow_window() {
        let long = "Bartholomew Longname";
        let message = || {
            vec![Message {
                sender: long.into(),
                ..dated(
                    "bart",
                    "09:30",
                    jiff::civil::date(2025, 12, 16),
                    "a year ago",
                )
            }]
        };
        let mut app = dated_app(TODAY, message());
        let header = header_on_screen(&screen(&mut app, 80, 24), long);
        assert_eq!(header, format!("● {long}  09:30 - 16 Dec 2025"));
        let mut app = dated_app(TODAY, message());
        let header = header_on_screen(&screen(&mut app, 40, 12), long);
        assert_eq!(header, format!("● {long}  09:30"));
        let mut app = dated_app(TODAY, message());
        let header = header_on_screen(&screen(&mut app, 28, 12), long);
        assert!(
            !header.contains(':') && !header.contains("Dec"),
            "{header:?}"
        );
    }

    #[test]
    fn the_date_style_setting_cycles_is_saved_and_redraws_the_headers() {
        use crate::modal::Setting;
        let dir = std::env::temp_dir().join(format!("matrix-rat-dates-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        let yesterday = jiff::civil::date(2026, 12, 15);
        let mut app = dated_app(TODAY, vec![dated("carol", "21:10", yesterday, "hi")]);
        app.set_config_file(&file);
        assert_eq!(app.setting_value(Setting::DateStyle), "16 Dec");
        assert_eq!(
            header_on_screen(&screen(&mut app, 80, 24), "carol"),
            "● carol  21:10 - 15 Dec"
        );
        for (label, saved, header) in [
            ("16.12.25", "dd.mm.yy", "● carol  21:10 - 15.12.26"),
            ("2025-12-16", "iso", "● carol  21:10 - 2026-12-15"),
            ("12/16/25", "us", "● carol  21:10 - 12/15/26"),
            ("off", "off", "● carol  21:10"),
            ("16 Dec", "day-month", "● carol  21:10 - 15 Dec"),
        ] {
            app.perform(Action::Setting(Setting::DateStyle));
            assert_eq!(app.setting_value(Setting::DateStyle), label);
            assert!(app.toast.as_ref().unwrap().0.contains(label));
            let config = crate::config::Config::load(&file).unwrap();
            assert_eq!(config.date_style.name(), saved);
            assert_eq!(header_on_screen(&screen(&mut app, 80, 24), "carol"), header);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
