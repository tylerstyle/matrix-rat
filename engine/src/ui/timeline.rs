//! The timeline: the messages of the open room, from its title to the scrollbar.
//!
//! Each message is laid out into rows of one line each. The rows of a room are kept from frame
//! to frame, and only the messages that changed are laid out again; [`draw`] then decides which
//! rows are in view and paints them, with everything that lies over them.
//!
//! | File | What is in it |
//! |---|---|
//! | `lay.rs` | what all messages are laid out with alike, and what comes of it |
//! | `flow.rs` | what a message takes from those before it: a new day, its sender's name |
//! | `message.rs` | the rows of one message, from top to bottom |
//! | `row.rs` | one row |
//! | `marker.rs` | what stands after the text: "(edited)", "sending", "not sent" |
//! | `picture.rs` | rows that are kept free for a picture or big emoji |
//! | `sound.rs` | the rows of a voice message that change while it plays |
//! | `poll.rs`, `preview.rs`, `reactions.rs` | a poll, the preview of a link, the chips of the reactions |
//! | `notes.rs` | transcripts and translations under a message, and the buttons that ask for them |
//! | `receipts.rs` | who has read up to where, at the end of a row |
//! | `memo.rs` | which messages are as they were, so that their rows are kept |
//! | `cache.rs` | the kept rows, what they depend on, and what a scrolled view holds on to |
//! | `title.rs`, `banners.rs`, `corners.rs` | around the messages: the title, lines above them, pills in the corners |

mod banners;
mod cache;
#[cfg(test)]
mod changes;
mod corners;
mod flow;
mod lay;
mod marker;
mod memo;
mod message;
mod notes;
mod picture;
mod poll;
mod preview;
mod reactions;
mod receipts;
mod row;
mod sound;
mod title;

use std::hash::{DefaultHasher, Hash, Hasher};

use banners::{draw_call_banner, draw_replaced_banner};
use cache::{Anchor, RowKey};
use corners::corner_pills;
use lay::{EmoteView, Lay, PreviewView};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
use row::INDENT;
use sound::sound_row;
use title::timeline_title;

use super::hit::{Button, HitId};
use super::jumbo;
use super::pills::{Pill, pill_row};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::images::EMOTE_CELLS;
use crate::model::{MsgKind, RoomKind, SendState};
use crate::text::{line_width, truncate, width};
use crate::theme::Role;

pub use banners::format_call_banner;
#[cfg(test)]
pub(crate) use cache::COLOUR_TRIES;
pub use cache::RowCache;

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
        let button = |label, action| Pill::new(label, HitId::Do(action));
        let (prompt, pills) = if room.kind == RoomKind::Invite {
            (
                " You are invited to this room.",
                vec![
                    button(" Accept ", Action::AcceptInvite),
                    button(" Decline ", Action::DeclineInvite),
                ],
            )
        } else {
            (
                " You asked to join this room — waiting for approval.",
                vec![button(" Withdraw ", Action::WithdrawKnock)],
            )
        };
        let line = Line::from(Span::styled(prompt, theme.style(Role::Muted)));
        crate::ui::draw_line(frame.buffer_mut(), inner, &line);
        if inner.height > 2 {
            let under = Rect::new(inner.x + 1, inner.y + 2, inner.width - 1, inner.height - 2);
            pill_row(frame, &mut app.hits, theme, under, &pills);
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
        emote_pictures: app.images.emote_rev(),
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

#[cfg(test)]
mod tests;
