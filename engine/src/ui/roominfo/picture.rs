//! The page of a room's settings that sets its picture.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::bottom_line::subview_news;
use super::buttons::slot_pills;
use crate::app::App;
use crate::images::AvatarKind;
use crate::lineedit::LineEdit;
use crate::manage::InfoPopup;
use crate::model::RoomKind;
use crate::text::{sanitize_line, truncate};
use crate::theme::Role;
use crate::ui::field::Field;
use crate::ui::form::{Form, Part, draw_form};
use crate::ui::hit::InputTarget;
use crate::ui::image::{Avatar, avatar_tile, draw_avatar};
use crate::ui::pills::in_one_row;
use crate::ui::text_popup::room_for_text;

const WIDTH: u16 = 68;

/// The columns of a room's tile, with the one after it.
const TILE: usize = 3;

#[expect(clippy::too_many_arguments)]
pub(super) fn draw(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    info: &InfoPopup,
    path: &mut LineEdit,
    focus: usize,
    error: Option<&str>,
    notice: Option<&str>,
) {
    // In the browser the field is the file picker's: a tap or Enter opens it.
    let browser = app.platform.is_browser();
    let (label, hint, footer) = if browser {
        (
            "Picture",
            "Tap Picture to choose an image, or drop one here.",
            "Tab focus · Enter apply · Esc back",
        )
    } else {
        (
            "Image path",
            "Drop an image file or press Tab inside Image path to complete.",
            "Tab path/focus · Enter apply · Esc back",
        )
    };
    let details = info.details.as_ref();
    let url = details.and_then(|details| details.avatar_url.as_deref());
    let room = usize::from(room_for_text(area, WIDTH));
    let now = if url.is_some() {
        "Picture set"
    } else {
        "No picture set"
    };
    let name = format!("{} · {now}", sanitize_line(&info.name));
    let name = truncate(&name, room.saturating_sub(TILE));
    let busy = info.busy.is_some();
    let picture = Field::new(label, path, InputTarget::RoomSettingAvatar);
    let buttons = buttons(url.is_some(), room);
    let notice = notice.or(info.notice.as_deref());
    let said = "Enter submits · Esc goes back";
    let mut parts = vec![
        // The tile is drawn into the columns before the name.
        Part::Words(vec![(
            format!("{:TILE$}{name}", ""),
            app.theme.style(Role::Text),
        )]),
        Part::Gap,
        Part::Field(picture.focused(focus == 0).waiting(busy).picker(browser)),
        Part::Words(vec![(hint.to_owned(), app.theme.style(Role::Muted))]),
        Part::Gap,
        Part::Buttons(slot_pills(focus, busy, &buttons)),
    ];
    parts.extend([Part::Gap, Part::Gap, Part::Gap, Part::Gap]);
    parts.push(Part::News(subview_news(app, info, error, notice, said)));
    let form = Form {
        width: WIDTH,
        title: "Room picture",
        footer,
        parts,
    };
    let places = draw_form(frame, app, area, form);
    let Some(head) = places.first().filter(|head| !head.is_empty()) else {
        return;
    };
    let tile = Rect::new(head.x, head.y, 2, 1);
    let theme = app.theme.clone();
    let letters = avatar_tile(&theme, &info.room_id, &info.name);
    frame.render_widget(letters, tile);
    if let Some(url) = url {
        let direct = details.is_some_and(|details| details.direct) || info.kind == RoomKind::Person;
        let avatar = Avatar::whole(tile, AvatarKind::from_direct(direct));
        draw_avatar(frame, &mut app.images, &theme, url, avatar, false);
    }
}

/// The buttons, each with its place in the order of Tab: in shorter words where there is no room
/// for all, as on a phone.
fn buttons(set_already: bool, room: usize) -> Vec<(usize, &'static str)> {
    let words = [
        ("[Set picture]", "[Remove picture]"),
        ("[Set picture]", "[Remove]"),
        ("[Set]", "[Remove]"),
    ];
    let words = words.map(|(set, remove)| {
        let mut buttons = vec![(1, set), (2, remove), (3, "[Back]")];
        buttons.retain(|(slot, _)| set_already || *slot != 2);
        buttons
    });
    in_one_row(words, room as u16)
}

#[cfg(test)]
mod tests;
