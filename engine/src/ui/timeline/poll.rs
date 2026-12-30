//! A poll: its question, an answer on each row with its votes, and a line that says how it is
//! counted.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::lay::Lay;
use super::marker::{marker, marker_lines, marker_width, push_marker};
use super::row::{INDENT, Row};
use crate::model::{Message, PollInfo, SendState};
use crate::text::{truncate, width, wrap};
use crate::theme::Role;
use crate::ui::hit::HitId;

/// Adds the rows of the poll of the message at `i` to `rows`.
pub(super) fn push_poll_rows(
    rows: &mut Vec<Row>,
    i: usize,
    message: &Message,
    poll: &PollInfo,
    repeated_shield: bool,
    lay: &Lay,
) {
    let Lay {
        max_width,
        body_width,
        theme,
        text_style,
        ..
    } = *lay;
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
        let wrapped = crate::ui::wrap_choice(mark, &answer.text, body_width);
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

#[cfg(test)]
mod tests;
