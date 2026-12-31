//! How a fact about the room is laid out: its label in a column of its own, and behind it what is
//! so, cut ([`fact`]) or on as many lines as it takes ([`wrapped_fact`]). Also how long messages
//! are kept, in words ([`format_retention`]).

use ratatui::text::{Line, Span};

use super::Entry;
use crate::matrix::RoomRetention;
use crate::text::{truncate, wrap_at_spaces};
use crate::theme::{Role, Theme};

const FACT_LABEL: usize = 12;

pub(super) fn fact(theme: &Theme, label: &str, value: String, role: Role, room: usize) -> Entry {
    Entry::Text(Line::from(vec![
        Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted)),
        Span::styled(
            truncate(&value, room.saturating_sub(FACT_LABEL)),
            theme.style(role),
        ),
    ]))
}

pub(super) fn wrapped_fact(
    theme: &Theme,
    label: &str,
    value: &str,
    role: Role,
    room: usize,
) -> Vec<Entry> {
    let value_w = room.saturating_sub(FACT_LABEL).max(1);
    let indent = " ".repeat(FACT_LABEL);
    wrap_at_spaces(value, value_w)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let prefix = if i == 0 {
                Span::styled(format!("{label:<FACT_LABEL$}"), theme.style(Role::Muted))
            } else {
                Span::raw(indent.clone())
            };
            Entry::Text(Line::from(vec![
                prefix,
                Span::styled(part, theme.style(role)),
            ]))
        })
        .collect()
}

fn retention_unit(n: u64, singular: &str, plural: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural}")
    }
}

fn format_retention_duration(d: std::time::Duration) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const YEAR: u64 = 365 * DAY;

    let secs = d.as_secs();
    if secs == 0 {
        return "0 seconds".to_owned();
    }
    if secs >= YEAR && secs.is_multiple_of(YEAR) {
        return retention_unit(secs / YEAR, "year", "years");
    }
    let days = secs / DAY;
    let hours = (secs % DAY) / HOUR;
    let minutes = (secs % HOUR) / MINUTE;
    let seconds = secs % MINUTE;

    let mut parts = Vec::with_capacity(2);
    for (value, singular, plural) in [
        (days, "day", "days"),
        (hours, "hour", "hours"),
        (minutes, "minute", "minutes"),
        (seconds, "second", "seconds"),
    ] {
        if value > 0 {
            parts.push(retention_unit(value, singular, plural));
            if parts.len() == 2 {
                break;
            }
        }
    }
    parts.join(" ")
}

pub(in crate::ui) fn format_retention(retention: RoomRetention) -> Option<String> {
    match (retention.min_lifetime, retention.max_lifetime) {
        (None, None) => None,
        (Some(min), None) => Some(format!(
            "Messages kept for at least {}",
            format_retention_duration(min)
        )),
        (None, Some(max)) => Some(format!(
            "Messages kept for up to {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) if min == max => Some(format!(
            "Messages kept for {}",
            format_retention_duration(max)
        )),
        (Some(min), Some(max)) => Some(format!(
            "Messages kept for {} to {}",
            format_retention_duration(min),
            format_retention_duration(max)
        )),
    }
}

#[cfg(test)]
mod tests;
