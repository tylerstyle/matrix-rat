//! The rows of one message, from the day line above it to the thread below it.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::flow::Before;
use super::lay::{Lay, Layout};
use super::marker::{MISMATCH_MARK, marker, marker_lines, marker_width, push_marker};
use super::picture::{big_rows, emote_pictures};
use super::poll::push_poll_rows;
use super::preview::{preview_rows, preview_url};
use super::reactions::{FAILED_CHIP, is_mxc_key, reaction_label};
use super::row::{AudioPart, EmoteSpot, Free, INDENT, ImageRow, Row, put_dot};
use super::sound::sound_rows;
use crate::action::Action;
use crate::highlight::Syntax;
use crate::images::Slot;
use crate::matrix::is_valid_mxc;
use crate::model::{Message, MsgKind, SendState, Shield, ThreadSummary};
use crate::rich::{self, Format, Rich, Segment};
use crate::text::{truncate, width, wrap};
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;
use crate::ui::jumbo;

/// The label that copies a code block, at the right end of its first line.
const COPY_LABEL: &str = "copy";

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

/// Lays out the message at `i` of its room: adds its rows to `out`, and the links and
/// custom emoji it wants fetched. `before`: what it takes from the messages before it.
/// Whether the colouring of its code was cut short for lack of time: laid out again, it
/// may get more colours (see [`crate::highlight::colour`]).
pub(super) fn message_rows(
    i: usize,
    message: &Message,
    before: Before,
    lay: &Lay,
    out: &mut Layout,
) -> bool {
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

#[cfg(test)]
mod tests;
