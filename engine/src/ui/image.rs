//! Drawing pictures: between the messages, small ones (room pictures, custom emoji),
//! and in the full-window viewer.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
#[cfg(not(target_family = "wasm"))]
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};

use super::hit::HitId;
use crate::app::App;
use crate::images::{AvatarKind, Encoded, ImageStore, ViewerContent, fit_cells, human_size};
use crate::model::ImageInfo;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};

/// The part of a message's picture that is on screen.
pub struct Inline<'a> {
    pub info: &'a ImageInfo,
    /// Where the visible rows go.
    pub area: Rect,
    /// Rows of the picture scrolled out above `area`.
    pub skip: u16,
    /// Size of the whole picture in cells.
    pub size: (u16, u16),
    /// Whether this thumbnail represents a playable video (draws a play badge).
    pub play_mark: bool,
    /// A popup is open on top of the timeline.
    pub covered: bool,
}

pub fn draw_inline(frame: &mut Frame, images: &mut ImageStore, theme: &Theme, inline: Inline) {
    let Inline {
        info,
        area,
        skip,
        size,
        play_mark,
        covered,
    } = inline;
    if area.width == 0 || area.height == 0 {
        return;
    }
    images.request(info);
    let area = Rect {
        width: area.width.min(size.0),
        ..area
    };
    match images.inline(&info.key, size, covered) {
        Some(encoded) => {
            let pending = !encoded.shown;
            render(frame, theme, encoded, area, skip);
            // The same picture can be on screen twice (a sticker sent twice). Only the
            // first copy drawn carries the data; the other refers to it and must not
            // be mistaken for a failed transmission, which would delete it.
            let carries_data = frame
                .buffer_mut()
                .cell((area.x, area.y))
                .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
            if pending && carries_data {
                images.sent_inline(&info.key, area.x, area.y);
            }
        }
        None => {
            let spinner = images.is_loading(&info.key).then(|| images.spinner());
            placeholder(frame, theme, area, skip, size, spinner, &info.name);
        }
    }
    // Keep the top-left cell `(area.x, area.y)` untouched because Kitty anchors
    // image placement data there; place the badge on the bottom-left row instead.
    if play_mark && area.height >= 2 && area.width >= 6 {
        frame.buffer_mut().set_stringn(
            area.x + 1,
            area.bottom() - 1,
            " ▶ ",
            3,
            theme.style(Role::UnreadBadge),
        );
    }
}

/// The part of a room's or a person's picture that is on screen.
#[derive(Clone, Copy)]
pub struct Avatar {
    /// Where the visible rows go.
    pub area: Rect,
    /// Rows of the picture scrolled out above `area`.
    pub skip: u16,
    /// Size of the whole picture in cells: it is made for that size.
    pub size: (u16, u16),
    /// User (circular) vs room/space (rounded square) in the browser overlay.
    pub kind: AvatarKind,
    /// Explicit background colour to expose around rounded corners in the browser when
    /// the adjacent cell is not the surrounding surface (e.g. an unread badge in the
    /// rooms bar). `None` samples the gap cell next to `area`.
    pub bg: Option<Color>,
}

impl Avatar {
    /// All of the picture, in `area`.
    pub fn whole(area: Rect, kind: AvatarKind) -> Self {
        Self {
            area,
            skip: 0,
            size: (area.width, area.height),
            kind,
            bg: None,
        }
    }

    /// A whole user picture, in `area`.
    pub fn user(area: Rect) -> Self {
        Self::whole(area, AvatarKind::User)
    }

    /// Overrides the background colour exposed around rounded browser avatars.
    pub fn with_bg(mut self, bg: Option<Color>) -> Self {
        self.bg = bg;
        self
    }
}

/// Clears the coloured initial tile beneath a placed browser avatar so the row's,
/// bar's, or modal's real background shows cleanly around rounded corners and behind
/// transparent avatar pixels without leaving the bold initial letter visible.
fn clear_browser_avatar_cells(
    frame: &mut Frame,
    theme: &Theme,
    area: Rect,
    explicit_bg: Option<Color>,
) {
    let frame_area = frame.area();
    let fallback_bg = theme.style(Role::Text).bg;
    let buffer = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        let row_bg = explicit_bg
            .or_else(|| {
                if area.right() < frame_area.right() {
                    buffer.cell((area.right(), y)).map(|c| c.bg)
                } else if area.left() > frame_area.left() {
                    buffer.cell((area.left() - 1, y)).map(|c| c.bg)
                } else {
                    fallback_bg
                }
            })
            .or(fallback_bg);
        let style = match row_bg {
            Some(bg) => Style::new().bg(bg),
            None => Style::new(),
        };
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.set_style(style);
                cell.modifier = Modifier::empty();
            }
        }
    }
}

/// Draws a room's or a person's picture over the cells of its coloured tile, once
/// there is one. Until then, and wherever pictures cannot be drawn, the tile stays.
pub fn draw_avatar(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    url: &str,
    avatar: Avatar,
    covered: bool,
) {
    let Avatar {
        area,
        skip,
        size,
        kind,
        bg,
    } = avatar;
    if images.browser_avatars() {
        if images.place_avatar(url, area, skip, size.1, kind, covered) {
            clear_browser_avatar_cells(frame, theme, area, bg);
        }
        return;
    }
    let Some(encoded) = images.avatar(url, size, covered) else {
        return;
    };
    let pending = !encoded.shown;
    // The tile's colour stays behind a picture with transparent parts; its bold
    // letter goes.
    frame
        .buffer_mut()
        .set_style(area, Style::new().remove_modifier(Modifier::all()));
    render(frame, theme, encoded, area, skip);
    // Two rooms can share a picture. Only the first one drawn carries the data; the
    // others just refer to it and must not be mistaken for a failed transmission.
    let carries_data = frame
        .buffer_mut()
        .cell((area.x, area.y))
        .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
    if pending && carries_data {
        images.sent_avatar(url, size, area.x, area.y);
    }
}

/// Draws a custom emoji's picture over the two cells kept for it, once it is there.
/// Until then, and wherever pictures cannot be drawn, the cells stay as they are.
pub fn draw_emote(
    frame: &mut Frame,
    images: &mut ImageStore,
    theme: &Theme,
    url: &str,
    area: Rect,
    covered: bool,
) {
    // Where its data was painted over in the last frame, a copy does not carry it
    // again: another one does (see `ImageStore::verify`).
    let covered = covered || images.emote_painted_over(area.x, area.y);
    let Some(encoded) = images.emote(url, covered) else {
        return;
    };
    let pending = !encoded.shown;
    // The background (a selected message, a reaction chip) stays behind the
    // picture's transparent parts; underlines and the like of the text around do not
    // belong on it.
    frame
        .buffer_mut()
        .set_style(area, Style::new().remove_modifier(Modifier::all()));
    render(frame, theme, encoded, area, 0);
    // The same emoji is often on screen many times: only the first one drawn carries
    // the data, as with room pictures. The others are drawn after it, or not at all
    // while it is not shown (see `ImageStore::emote`).
    let carries_data = frame
        .buffer_mut()
        .cell((area.x, area.y))
        .is_some_and(|cell| cell.symbol().starts_with('\x1b'));
    if pending && carries_data {
        images.sent_emote(url, area.x, area.y);
    }
}

/// Colored 2-cell avatar tile style shared across sidebar, profile popups, and composer.
pub fn avatar_tile_style(theme: &Theme, color_key: &str) -> Style {
    Style::new()
        .fg(theme.style(Role::UnreadBadge).fg.unwrap_or_default())
        .bg(theme.user_color(color_key))
        .add_modifier(Modifier::BOLD)
}

/// Renders a 2-cell colored avatar tile span with the user's or room's initial.
pub fn avatar_tile(theme: &Theme, color_key: &str, name: &str) -> Span<'static> {
    Span::styled(
        super::sidebar::initial(name),
        avatar_tile_style(theme, color_key),
    )
}

/// Puts an encoded picture into the frame, leaving out the first `skip` rows and
/// whatever does not fit into `area`.
#[cfg(not(target_family = "wasm"))]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    let position = SignedPosition {
        x: 0,
        y: -(skip.min(i16::MAX as u16) as i16),
    };
    frame.render_widget(SlicedImage::new(&encoded.protocol, position), area);
    if matches!(encoded.protocol, SlicedProtocol::Halfblocks(_)) {
        // Half blocks are 24-bit colours; bring them down where the terminal has fewer.
        let buffer = frame.buffer_mut();
        let downgrade = |color: Color| {
            if let Color::Rgb(r, g, b) = color {
                theme.color(r, g, b)
            } else {
                color
            }
        };
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.fg = downgrade(cell.fg);
                    cell.bg = downgrade(cell.bg);
                }
            }
        }
    }
}

/// Puts an encoded half-block picture into the frame in the browser, leaving out the
/// first `skip` rows and clipping to `area`.
#[cfg(target_family = "wasm")]
fn render(frame: &mut Frame, theme: &Theme, encoded: &Encoded, area: Rect, skip: u16) {
    match &encoded.protocol {
        crate::images::SlicedProtocol::Halfblocks(grid) => {
            grid.render(area, skip, frame.buffer_mut(), theme);
        }
    }
}

/// A frame the size of the picture, with its name in the middle.
fn placeholder(
    frame: &mut Frame,
    theme: &Theme,
    area: Rect,
    skip: u16,
    size: (u16, u16),
    spinner: Option<&str>,
    name: &str,
) {
    let style = theme.style(Role::Muted);
    let (cols, rows) = (usize::from(area.width), size.1);
    let label = match spinner {
        Some(spinner) => format!("{spinner} {name}"),
        None => name.to_owned(),
    };
    let framed = cols >= 6 && rows >= 3;
    let label_row = if framed { rows / 2 } else { 0 };
    for n in 0..area.height {
        let row = skip + n;
        let text = if !framed {
            if row == label_row {
                truncate(&label, cols)
            } else {
                String::new()
            }
        } else if row == 0 {
            format!("╭{}╮", "─".repeat(cols - 2))
        } else if row + 1 == rows {
            format!("╰{}╯", "─".repeat(cols - 2))
        } else if row == label_row {
            let label = truncate(&label, cols - 4);
            let fill = cols - 4 - width(&label);
            format!(
                "│ {}{label}{} │",
                " ".repeat(fill / 2),
                " ".repeat(fill - fill / 2)
            )
        } else {
            format!("│{}│", " ".repeat(cols - 2))
        };
        frame.render_widget(
            Line::from(Span::styled(text, style)),
            Rect::new(area.x, area.y + n, area.width, 1),
        );
    }
}

/// The viewer: one picture as large as the window allows. Any click closes it.
pub fn draw_viewer(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(viewer) = &app.images.viewer else {
        return;
    };
    let theme = &app.theme;
    let name = viewer.info.name.clone();
    let mut title = name.clone();
    if let Some((w, h)) = viewer.original {
        title.push_str(&format!(" · {w}×{h}"));
    }
    if let Some(size) = viewer.info.size {
        title.push_str(&format!(" · {}", human_size(size)));
    }
    let title = truncate(&title, usize::from(area.width.saturating_sub(6)));
    // The way to the system's viewer is named: in here a picture may be only blocks.
    let hint = match app
        .keymap
        .label_in(
            crate::keymap::Context::Timeline,
            crate::action::Action::OpenExternal,
        )
        .filter(|_| crate::action::Action::OpenExternal.available_on(app.platform))
    {
        Some(key) => format!(" {key} system viewer · Esc close "),
        None => " Esc close ".to_owned(),
    };
    let hint_width = crate::text::width(&hint);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.style(Role::OverlayBorder))
        .style(theme.style(Role::Text))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(Role::TitleFocused),
        )))
        .title_bottom(Line::from(Span::styled(hint, theme.style(Role::Muted))).right_aligned());
    // The viewer covers the status line, where a notice would be: a question before a
    // large download, or how saving went, is said here.
    let block = match &app.toast {
        Some((text, _)) => {
            let room = usize::from(area.width).saturating_sub(hint_width + 8);
            let notice = truncate(&crate::text::sanitize_line(text), room);
            if notice.is_empty() {
                block
            } else {
                block.title_bottom(
                    Line::from(Span::styled(
                        format!(" {notice} "),
                        theme.style(Role::Toast),
                    ))
                    .left_aligned(),
                )
            }
        }
        None => block,
    };
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    app.hits.add(area, HitId::Backdrop);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let covered = app.modal.is_some() || app.help_open;
    let font = app.images.graphics.font;
    let size = app
        .images
        .viewer_pixels()
        .map(|pixels| fit_cells(pixels, font, (inner.width, inner.height)))
        .unwrap_or((1, 1));
    let mut sent = None;
    let message = match app.images.viewer_content(size, covered) {
        ViewerContent::Ready(encoded) => {
            let rect = Rect::new(
                inner.x + (inner.width - size.0.min(inner.width)) / 2,
                inner.y + (inner.height - size.1.min(inner.height)) / 2,
                size.0.min(inner.width),
                size.1.min(inner.height),
            );
            render(frame, theme, encoded, rect, 0);
            if !encoded.shown {
                sent = Some((rect.x, rect.y));
            }
            None
        }
        ViewerContent::Loading => Some((format!("Loading {name}…"), true, Role::Muted)),
        ViewerContent::Preparing => Some(("Preparing the picture…".to_owned(), true, Role::Muted)),
        ViewerContent::Failed(reason) => Some((format!("{name}: {reason}"), false, Role::Error)),
    };
    if let Some((x, y)) = sent {
        app.images.sent_viewer(x, y);
    }
    if let Some((text, busy, role)) = message {
        let text = if busy {
            format!("{} {text}", app.images.spinner())
        } else {
            text
        };
        let text = truncate(&text, usize::from(inner.width));
        let line =
            Line::from(Span::styled(text, app.theme.style(role))).alignment(Alignment::Center);
        frame.render_widget(
            line,
            Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1),
        );
    }
}

/// Runs last in a frame: checks which picture transmissions survived whatever was drawn
/// after them.
pub fn verify(frame: &mut Frame, app: &mut App) {
    let buffer = frame.buffer_mut();
    app.images.verify(|x, y| {
        buffer
            .cell((x, y))
            .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
    });
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::images::testing::{decoded, kitty, remote_image};
    use crate::theme::DEFAULT_THEME;

    /// Draws the picture at both places, then checks the frame as `verify` does.
    /// Gives the number of cells that carry a transmission.
    fn draw_twice(
        terminal: &mut Terminal<TestBackend>,
        images: &mut ImageStore,
        info: &ImageInfo,
        at: [Rect; 2],
    ) -> usize {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        images.begin_frame();
        terminal
            .draw(|frame| {
                for area in at {
                    let inline = Inline {
                        info,
                        area,
                        skip: 0,
                        size: (area.width, area.height),
                        play_mark: false,
                        covered: false,
                    };
                    draw_inline(frame, images, &theme, inline);
                }
                let buffer = frame.buffer_mut();
                images.verify(|x, y| {
                    buffer
                        .cell((x, y))
                        .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
                });
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .iter()
            .filter(|cell| cell.symbol().starts_with('\x1b'))
            .count()
    }

    #[test]
    fn a_picture_on_screen_twice_is_sent_once_and_kept() {
        // A sticker sent twice: two messages with the same picture.
        let info = remote_image("mxc://example.org/sticker", Some((160, 100)));
        let mut images = ImageStore::new(kitty());
        images.begin_frame();
        images.request(&info);
        images.on_loaded(&info.key, false, Ok(decoded(160, 100)));
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        let at = [Rect::new(2, 1, 16, 5), Rect::new(2, 10, 16, 5)];

        // The first copy carries the picture and the second refers to it: the terminal
        // keeps what it was sent.
        assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 1);
        assert!(images.cleanup_sequence(false).is_empty());
        // And it is not sent again.
        for _ in 0..2 {
            assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 0);
            assert!(images.cleanup_sequence(false).is_empty());
        }
    }

    #[test]
    fn browser_draw_places_room_user_composer_modal_avatars_and_hides_under_overlays() {
        use crate::action::Action;
        use crate::images::AvatarKind;
        use crate::matrix::{MatrixEvent, OwnProfile};
        use crate::model::RoomKind;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);

        const ROOM_URL: &str = "mxc://example.org/group-room";
        const USER_URL: &str = "mxc://example.org/dm-person";
        const OWN_URL: &str = "mxc://example.org/own-avatar";

        // Assign avatars to a group room, a direct chat (Person), and own profile.
        let room_idx = app
            .rooms
            .iter()
            .position(|r| !r.direct && r.kind != RoomKind::Person)
            .expect("demo has a group room");
        let dm_idx = app
            .rooms
            .iter()
            .position(|r| r.direct || r.kind == RoomKind::Person)
            .expect("demo has a direct chat");
        app.rooms[room_idx].avatar = Some(ROOM_URL.into());
        app.rooms[dm_idx].avatar = Some(USER_URL.into());
        app.own_profile = Some(OwnProfile {
            display_name: Some("Alice".into()),
            avatar: Some(OWN_URL.into()),
            ..OwnProfile::default()
        });

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        // First draw queues avatar downloads; initial tiles remain intact in the grid.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        let queued = app.images.take_avatar_requests();
        assert!(queued.contains(&ROOM_URL.to_owned()), "{queued:?}");
        assert!(queued.contains(&USER_URL.to_owned()), "{queued:?}");
        assert!(queued.contains(&OWN_URL.to_owned()), "{queued:?}");

        // Deliver decoded avatars through the normal MatrixEvent path.
        for url in [ROOM_URL, USER_URL, OWN_URL] {
            app.on_matrix(MatrixEvent::Avatar {
                url: url.into(),
                result: Ok(decoded(96, 96)),
            });
        }

        // Second draw places all three avatars with the right shapes and clears their tiles.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let placements = app.avatar_placements().to_vec();
        assert_eq!(placements.len(), 3, "{placements:?}");
        let room_p = placements
            .iter()
            .find(|p| p.kind == AvatarKind::Room)
            .expect("group room placement");
        assert_eq!((room_p.width, room_p.height), (2, 1));
        assert_eq!(
            placements
                .iter()
                .filter(|p| p.kind == AvatarKind::User)
                .count(),
            2
        );
        // Placed tile cells are cleared to spaces so rounded corners do not show the bold
        // initial underneath.
        let buf = terminal.backend().buffer();
        for p in &placements {
            for x in p.x..p.x + p.width {
                assert_eq!(buf[(x, p.y)].symbol(), " ");
            }
        }

        // Help hides every background placement.
        app.perform(Action::ToggleHelp);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.perform(Action::ToggleHelp);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.avatar_placements().len(), 3);

        // Picture viewer hides every background placement and restores them when closed.
        app.images.open_viewer(&remote_image(
            "mxc://example.org/viewer-pic",
            Some((64, 64)),
        ));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.images.close_viewer();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert_eq!(app.avatar_placements().len(), 3);

        // Settings modal hides every background placement.
        app.perform(Action::OpenSettings);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.avatar_placements().is_empty());
        app.modal = None;

        // OwnProfile modal hides background placements but places its OWN user avatar.
        app.perform(Action::Setting(crate::modal::Setting::Profile));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let modal_placements = app.avatar_placements().to_vec();
        assert_eq!(modal_placements.len(), 1, "{modal_placements:?}");
        assert_eq!(modal_placements[0].kind, AvatarKind::User);
        app.modal = None;

        // With room previews on, sidebar avatars span 4×2 cells.
        app.room_previews = true;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let preview_room = app
            .avatar_placements()
            .iter()
            .find(|p| p.kind == AvatarKind::Room)
            .expect("room preview placement");
        assert_eq!((preview_room.width, preview_room.height), (4, 2));
        assert_eq!(preview_room.total_rows, 2);
        assert_eq!(preview_room.skip, 0);
    }
}
