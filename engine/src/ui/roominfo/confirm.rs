//! The pages of a room's settings that say what something does before it is done: encryption, a
//! new version of the room, its place in the public directory.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::bottom_line::subview_news;
use super::buttons::slot_pills;
use crate::app::App;
use crate::lineedit::LineEdit;
use crate::manage::InfoPopup;
use crate::text::{sanitize_line, truncate, wrap_at_spaces};
use crate::theme::Role;
use crate::ui::field::Field;
use crate::ui::form::{Form, Part, draw_form, fit_lines, most_rows};
use crate::ui::hit::InputTarget;
use crate::ui::pills::in_one_row;
use crate::ui::text_popup::room_for_text;

/// The widest such a page gets.
const WIDTH: u16 = 66;

/// The button that does it, in long and in short words, and the one that does not: in words that
/// leave both in one row of `room` columns. On a narrow screen a second row for them is one less
/// for what has to be said.
fn go_or_not([long, short]: [&'static str; 2], room: u16) -> Vec<(usize, &'static str)> {
    let ways = [(long, "[Cancel]"), (short, "[Cancel]"), (short, "[Back]")];
    in_one_row(ways.map(|(go, not)| vec![(1, go), (2, not)]), room)
}

pub(super) fn draw_encrypt(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &InfoPopup,
    confirm: &mut LineEdit,
    focus: usize,
    error: Option<&str>,
) {
    const WARNING: &str = "Turning on encryption cannot be undone.";
    // One line of the narrowest window has no more than 16 columns.
    const SHORTER: [&str; 2] = ["This cannot be undone.", "Can't be undone."];
    const AFTER: &str = "You will not be able to turn encryption off later.";

    let room = usize::from(room_for_text(area, WIDTH)).max(1);
    let lines = |text: &str| wrap_at_spaces(text, room).len();
    let buttons = go_or_not(["[Turn encryption on]", "[Turn on]"], room as u16);
    // The rows for something to read, beside the one of the field and the one of the buttons.
    // That it cannot be undone is said whole in every window: in one short line where the long
    // words have no room beside a line of the news, and in place of the hint where there is a
    // single row. (An error has that row for itself.)
    let rows = usize::from(most_rows(area)).saturating_sub(2);
    let fits = |text: &str, rest: usize| lines(text) + rest <= rows;
    let shorter = SHORTER[usize::from(lines(SHORTER[0]) > 1)];
    let hint = if rows > 1 {
        "Type ENCRYPT in capitals, then press Enter."
    } else if fits(WARNING, 0) {
        WARNING
    } else {
        shorter
    };
    let warning = if fits(WARNING, 1) { WARNING } else { shorter };
    let mut news = subview_news(app, info, error, None, hint);
    let said = wrap_at_spaces(&sanitize_line(&news.text), room);
    let said = said.into_iter().map(|line| (line, ())).collect();
    let said = fit_lines(said, rows.saturating_sub(lines(warning)).max(1), room);
    let said: Vec<String> = said.into_iter().map(|(line, ())| line).collect();
    news.text = said.join(" ");
    // A hint gives way to the words, all but its first line.
    let beside = if news.role == Role::Muted {
        1
    } else {
        said.len()
    };
    let red = app.theme.style(Role::Error).add_modifier(Modifier::BOLD);
    let plain = app.theme.style(Role::Text);
    let mut words = vec![(warning.to_owned(), red), (AFTER.to_owned(), plain)];
    if !fits(warning, beside + lines(AFTER)) {
        words.truncate(1);
    }
    let busy = info.busy.is_some();
    let word = Field::new("Type ENCRYPT", confirm, InputTarget::RoomSettingEncrypt);
    let mut parts = vec![
        Part::Words(words),
        Part::Gap,
        Part::Field(word.focused(focus == 0).waiting(busy)),
        Part::Gap,
        Part::Buttons(slot_pills(focus, busy, &buttons)),
    ];
    // Short words make no lower window.
    let blank = 5usize.saturating_sub(lines(WARNING) + lines(AFTER));
    parts.extend((0..blank).map(|_| Part::Gap));
    parts.push(Part::News(news));
    let form = Form {
        width: WIDTH,
        title: "Turn encryption ON",
        footer: "Tab switch · Enter confirm · Esc cancel",
        parts,
    };
    draw_form(frame, app, area, form);
}

/// What upgrading the room does: a new room, the old one closed, the members following by
/// themselves.
pub(super) fn draw_upgrade(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &InfoPopup,
    focus: usize,
    error: Option<&str>,
    scroll: &mut usize,
) {
    let details = info.details.as_ref();
    let version = details
        .and_then(|details| details.version.as_deref())
        .map_or_else(String::new, |version| {
            format!(" (this one is version {version})")
        });
    let text = vec![
        "This makes a new room and closes this one for good.".to_owned(),
        format!(
            "The new room gets the server's current room version{version} and this room's name, \
             topic, settings and permissions. The messages stay here."
        ),
        "Members have to follow by themselves: this room shows them the way. Bots and \
         integrations have to be added to the new room again."
            .to_owned(),
    ];
    let question = Question {
        title: "Upgrade room",
        first: Role::Error,
        text,
        go: ["[Upgrade room]", "[Upgrade]"],
        hint: "The new room opens when ready.",
        error,
    };
    draw_question(frame, app, area, info, question, focus, scroll);
}

/// What the public directory shows of a room, said before the room is listed there.
pub(super) fn draw_list(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &InfoPopup,
    focus: usize,
    scroll: &mut usize,
) {
    let details = info.details.as_ref();
    let server = details
        .and_then(|details| details.own_homeserver.as_deref())
        .map_or_else(
            || "your homeserver".to_owned(),
            |server| truncate(&sanitize_line(server), 60),
        );
    let (what, go) = if info.space {
        ("space", ["[List space]", "[List]"])
    } else {
        ("room", ["[List room]", "[List]"])
    };
    let mut text = vec![
        format!("This makes the {what} public in the directory of {server}."),
        format!(
            "Anyone on the server can then find the {what}'s name, topic and picture there, and \
             how many people are in it. Some servers show their directory to everyone."
        ),
        "Who can join stays as it is.".to_owned(),
    ];
    if details.and_then(|details| details.encrypted) == Some(true) {
        text.push(
            "The messages stay encrypted; the name, the topic and the picture are not.".to_owned(),
        );
    }
    let question = Question {
        title: "Public directory",
        first: Role::Text,
        text,
        go,
        hint: "It can be taken off again later.",
        error: None,
    };
    draw_question(frame, app, area, info, question, focus, scroll);
}

/// A question that takes some explaining.
struct Question<'a> {
    title: &'a str,
    /// By paragraphs. The first says the most.
    text: Vec<String>,
    /// How the first one looks, in bold.
    first: Role,
    /// The button that does it, in long and in short words.
    go: [&'static str; 2],
    /// The last line while there is nothing else to say.
    hint: &'a str,
    error: Option<&'a str>,
}

/// Its text scrolls where the screen is too low for it (↑↓, Page Up/Down, the wheel), and the
/// buttons stay.
fn draw_question(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &InfoPopup,
    question: Question,
    focus: usize,
    scroll: &mut usize,
) {
    let mut text = Vec::new();
    for (at, paragraph) in question.text.into_iter().enumerate() {
        let mut style = app.theme.style(Role::Text);
        if at == 0 {
            style = app.theme.style(question.first).add_modifier(Modifier::BOLD);
        } else {
            text.push((String::new(), style));
        }
        text.push((paragraph, style));
    }
    let buttons = go_or_not(question.go, room_for_text(area, WIDTH));
    let parts = vec![
        Part::Scrolled(text, scroll),
        Part::Gap,
        Part::Buttons(slot_pills(focus, info.busy.is_some(), &buttons)),
        Part::Gap,
        Part::News(subview_news(app, info, question.error, None, question.hint)),
    ];
    let form = Form {
        width: WIDTH,
        title: question.title,
        footer: "Tab switch · Enter confirm · Esc cancel",
        parts,
    };
    draw_form(frame, app, area, form);
}

#[cfg(test)]
mod tests;
