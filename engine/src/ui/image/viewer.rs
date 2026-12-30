//! The viewer: one picture, or a video's still picture, in the whole window, with its name, its
//! buttons and the sides that lead to the next one. What it shows is chosen in `app/media/`.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};

use super::cleared::clear_browser_cells;
use super::render;
use crate::app::{App, ViewerNav};
use crate::images::{ViewerContent, fit_cells, human_size};
use crate::text::{truncate, width, wrap_at_spaces};
use crate::theme::Role;
use crate::ui::hit::HitId;

/// The viewer: one picture as large as the window allows. Any click closes it.
pub fn draw_viewer(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(viewer) = &app.images.viewer else {
        return;
    };
    let theme = &app.theme;
    let nav = app.viewer_nav();
    // From the gallery, the entry's own name and size: a video's, not its still
    // picture's; from the timeline, the picture's exact name, size and attachment.
    let (name, size, can_download) = if let Some(item) = app.gallery_viewed() {
        (item.name.clone(), item.size, item.attachment().is_some())
    } else if let Some(tv) = app.timeline_viewed() {
        (tv.name.clone(), tv.size, tv.attachment.is_some())
    } else {
        (
            viewer.info.name.clone(),
            viewer.info.size,
            viewer.info.attachment().is_some(),
        )
    };
    let mut title = match nav {
        Some(nav) => format!("{}/{} · {name}", nav.at, nav.of),
        None => name.clone(),
    };
    if let Some((w, h)) = viewer.original {
        title.push_str(&format!(" · {w}×{h}"));
    }
    if let Some(size) = size {
        title.push_str(&format!(" · {}", human_size(size)));
    }
    let title = truncate(&title, usize::from(area.width.saturating_sub(6)));
    // The way to the system's viewer is named: in here a picture may be only blocks.
    let open_key = app
        .keymap
        .label_in(
            crate::keymap::Context::Timeline,
            crate::action::Action::OpenExternal,
        )
        .filter(|_| crate::action::Action::OpenExternal.available_on(app.platform));
    let save_key = (!app.platform.is_browser() && can_download)
        .then(|| {
            app.keymap.label_in(
                crate::keymap::Context::Timeline,
                crate::action::Action::Save,
            )
        })
        .flatten();
    let full_hint = match (save_key, open_key) {
        (Some(save), Some(open)) => format!(" {save} download · {open} system viewer · Esc close "),
        (Some(save), None) => format!(" {save} download · Esc close "),
        (None, Some(open)) => format!(" {open} system viewer · Esc close "),
        (None, None) => " Esc close ".to_owned(),
    };
    let max_hint = usize::from(area.width.saturating_sub(2));
    // A notice (toast, or ongoing older-picture pagination) gets up to half the bottom
    // line: the hint gives way.
    let notice_text = app
        .toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .or_else(|| {
            app.viewer_loading_older()
                .then_some("Looking for older pictures…")
        });
    let max_hint = match notice_text {
        Some(text) => {
            let notice = width(&crate::text::sanitize_line(text)) + 2;
            max_hint.saturating_sub(notice.min(usize::from(area.width) / 2) + 6)
        }
        None => max_hint,
    };
    let hint = if let Some(nav) = nav {
        viewer_nav_hint(nav, save_key, open_key, max_hint)
    } else if crate::text::width(&full_hint) <= max_hint {
        full_hint
    } else if let (Some(save), Some(open)) = (save_key, open_key) {
        let short = format!(" {save} save · {open} open · Esc close ");
        if crate::text::width(&short) <= max_hint {
            short
        } else {
            " Esc close ".to_owned()
        }
    } else {
        " Esc close ".to_owned()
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
    // large download, how saving went, or an ongoing look for older pictures is said here.
    let block = match notice_text {
        Some(text) => {
            let room = usize::from(area.width).saturating_sub(hint_width + 8);
            let notice = crate::text::sanitize_line(text);
            let notice = truncate(App::viewer_notice(&notice, room), room);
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

    let play = nav.is_some_and(|nav| nav.video);
    let show_buttons = (can_download || play) && inner.height >= 3 && inner.width >= 12;
    let mut pic_area = if show_buttons {
        Rect::new(inner.x, inner.y, inner.width, inner.height - 1)
    } else {
        inner
    };
    if show_buttons {
        viewer_buttons(frame, app, inner, can_download, play);
    }
    if let Some(nav) = nav
        && pic_area.width >= 4 * SIDE
    {
        pic_area = viewer_sides(frame, app, pic_area, nav);
    }

    let covered = app.modal.is_some() || app.help_open;
    let font = app.images.graphics.font;
    let size = app
        .images
        .viewer_pixels()
        .map(|pixels| fit_cells(pixels, font, (pic_area.width, pic_area.height)))
        .unwrap_or((1, 1));
    let rect = Rect::new(
        pic_area.x + (pic_area.width - size.0.min(pic_area.width)) / 2,
        pic_area.y + (pic_area.height - size.1.min(pic_area.height)) / 2,
        size.0.min(pic_area.width),
        size.1.min(pic_area.height),
    );
    if app.images.place_viewer_picture(rect, covered) {
        let guard = clear_browser_cells(
            frame,
            &app.theme,
            rect,
            false,
            Some(app.theme.style(Role::Text)),
        );
        app.images.set_last_picture_guard(guard);
        if let Some(info) = app.images.viewer_info().cloned() {
            app.images.set_last_picture_plays(&info, true);
        }
        return;
    }
    if covered && app.images.is_viewer_bitmap_ready() {
        return;
    }
    let theme = &app.theme;
    let mut sent = None;
    let mut kitty_id = None;
    let mut drawn = false;
    let info = app.images.viewer_info().cloned();
    if let Some(info) = &info {
        app.images.place_first_frame(&info.key, true, size, covered);
    }
    let message = match app.images.viewer_content(size, covered) {
        ViewerContent::Ready(encoded) => {
            render(frame, theme, encoded, rect, 0);
            kitty_id = encoded.kitty_id;
            if !encoded.shown {
                sent = Some((rect.x, rect.y));
            }
            drawn = true;
            None
        }
        ViewerContent::Loading => Some((format!("Loading {name}…"), true)),
        ViewerContent::Preparing => Some(("Preparing the picture…".to_owned(), true)),
        ViewerContent::Failed(reason) => Some((reason.to_owned(), false)),
    };
    app.images.drew(rect, 0, kitty_id);
    if let Some((x, y)) = sent {
        app.images.sent_viewer(x, y);
    }
    // Not a video's preview picture, stepped to in the gallery.
    if let Some(info) = info.filter(|_| drawn && !play) {
        app.images.motion_drawn(&info, true, size, covered);
    }
    if let Some((text, busy)) = message {
        let room = usize::from(pic_area.width);
        let (lines, role) = if busy {
            let text = format!("{} {text}", app.images.spinner());
            (vec![truncate(&text, room)], Role::Muted)
        } else {
            (failed_words(&name, &text, room), Role::Error)
        };
        let above = (lines.len() as u16 / 2).min(pic_area.height / 2);
        let top = pic_area.y + pic_area.height / 2 - above;
        for (text, y) in lines.into_iter().zip(top..pic_area.bottom()) {
            let line =
                Line::from(Span::styled(text, app.theme.style(role))).alignment(Alignment::Center);
            crate::ui::draw_line(
                frame.buffer_mut(),
                Rect::new(pic_area.x, y, pic_area.width, 1),
                &line,
            );
        }
    }
}

/// Why the picture `name` is not there, in lines of `room` columns. The reason is always whole: the
/// name, which the title says too, gives way to it, and a long reason has several lines.
fn failed_words(name: &str, reason: &str, room: usize) -> Vec<String> {
    /// Less of a name says nothing.
    const LEAST_NAME: usize = 6;
    let left = room.saturating_sub(width(reason) + 2);
    let named = width(name);
    // (It may be empty, or made of characters that nobody sees.)
    if named > 0 && (named <= left || left >= LEAST_NAME) {
        return vec![format!("{}: {reason}", truncate(name, left))];
    }
    wrap_at_spaces(reason, room)
}

/// Columns of each side of the viewer when stepping is available: what is clicked (or
/// tapped) to step to the older (`‹`) or newer (`›`) picture or video.
const SIDE: u16 = 3;

/// The viewer's hint when stepping is active: the arrows, Play for a gallery video, then
/// as much of saving as fits `max` columns; Esc returns to the gallery list (`Esc back`)
/// or straight to the chat (`Esc close`).
fn viewer_nav_hint(
    nav: ViewerNav,
    save_key: Option<&str>,
    open_key: Option<&str>,
    max: usize,
) -> String {
    let start = if nav.video {
        "← → · Enter play"
    } else {
        "← →"
    };
    let esc = if nav.from_gallery {
        "Esc back"
    } else {
        "Esc close"
    };
    // A video's Play is the system's viewer (the desktop's player) where there is
    // one: it is not named twice.
    let open_key = open_key.filter(|_| !nav.video);
    let long = [
        save_key.map(|key| format!("{key} download")),
        open_key.map(|key| format!("{key} system viewer")),
    ];
    let short = [
        save_key.map(|key| format!("{key} save")),
        open_key.map(|key| format!("{key} open")),
    ];
    let joined = |middle: &[Option<String>]| {
        let parts: Vec<&str> = std::iter::once(start)
            .chain(middle.iter().flatten().map(String::as_str))
            .chain(std::iter::once(esc))
            .collect();
        format!(" {} ", parts.join(" · "))
    };
    [
        joined(&long),
        joined(&short),
        joined(&[]),
        format!(" {esc} "),
    ]
    .into_iter()
    .find(|hint| width(hint) <= max)
    .unwrap_or_default()
}

/// The buttons on the viewer's last row, side by side: Play (a video of the
/// gallery) and Download. Where both do not fit, Download gets shorter, then Play
/// goes: Enter still plays, and Download works everywhere.
fn viewer_buttons(frame: &mut Frame, app: &mut App, inner: Rect, download: bool, play: bool) {
    const GAP: usize = 2;
    let room = usize::from(inner.width);
    let mut buttons: Vec<(&str, HitId)> = Vec::new();
    if play {
        buttons.push((" ▶ Play ", HitId::ViewerPlay));
    }
    if download {
        let label = if inner.width < 21 {
            " Download "
        } else {
            " Download original "
        };
        buttons.push((label, HitId::Do(crate::action::Action::Save)));
    }
    let total = |buttons: &[(&str, HitId)]| {
        buttons.iter().map(|(label, _)| width(label)).sum::<usize>()
            + GAP * buttons.len().saturating_sub(1)
    };
    if total(&buttons) > room
        && let Some(last) = buttons.last_mut()
        && download
    {
        last.0 = " Download ";
    }
    if total(&buttons) > room && buttons.len() > 1 {
        buttons.remove(0);
    }
    let mut x = inner.x + (room.saturating_sub(total(&buttons)) / 2) as u16;
    for (label, hit) in buttons {
        let w = width(label) as u16;
        let rect = Rect::new(x, inner.bottom() - 1, w.min(inner.right() - x), 1);
        frame.render_widget(
            Line::from(Span::styled(label, app.theme.style(Role::Pill))),
            rect,
        );
        app.hits.add(rect, hit);
        x = x.saturating_add(w + GAP as u16);
    }
}

/// The viewer's sides when stepping is active: a click or a tap on the left (`‹`) shows
/// the older picture (or video in the gallery), on the right (`›`) the newer one; a side
/// with nothing more that way is dimmed. Gives what is left for the picture.
fn viewer_sides(frame: &mut Frame, app: &mut App, area: Rect, nav: ViewerNav) -> Rect {
    let middle = area.y + area.height / 2;
    for (x, older, mark, there) in [
        (area.x, true, "‹", nav.older),
        (area.right() - SIDE, false, "›", nav.newer),
    ] {
        let role = if there {
            Role::TitleFocused
        } else {
            Role::Muted
        };
        frame.render_widget(
            Line::from(Span::styled(mark, app.theme.style(role))).alignment(Alignment::Center),
            Rect::new(x, middle, SIDE, 1),
        );
        app.hits.add(
            Rect::new(x, area.y, SIDE, area.height),
            HitId::ViewerStep(older),
        );
    }
    Rect::new(area.x + SIDE, area.y, area.width - 2 * SIDE, area.height)
}

#[cfg(test)]
mod tests;
