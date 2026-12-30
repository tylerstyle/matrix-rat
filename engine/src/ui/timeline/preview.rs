//! The preview of a link, under the message that has it: which link gets one, and its rows.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::lay::PreviewView;
use super::row::{INDENT, Row};
use crate::model::{Message, MsgKind, SendState};
use crate::previews::Preview;
use crate::rich::Rich;
use crate::text::{truncate, width, wrap};
use crate::theme::{Role, Theme};

/// The address that gets a preview under `message`: its first link, when previews are on
/// for this room and the message is an ordinary, sent text from someone who is not
/// ignored (a redacted message, one that could not be decrypted, a picture or a file has
/// none), and the address is one the server is asked about.
pub(super) fn preview_url<'r>(
    message: &Message,
    rich: &'r Rich,
    view: &PreviewView,
) -> Option<&'r str> {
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

/// The rows under a message for its link's preview: the title in bold, and up to two
/// lines of description. Plain text only: it is from whoever wrote the page.
pub(super) fn preview_rows(
    preview: &Preview,
    msg: usize,
    body_width: usize,
    theme: &Theme,
) -> Vec<Row> {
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
