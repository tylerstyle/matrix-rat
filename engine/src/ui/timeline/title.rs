//! The title of the pane: the room's name, and the networks it is bridged to.

use crate::text::{truncate, width};

/// Builds the timeline pane title (`#room`, `@person`, or `Thread · …`), appending
/// ` · via <networks>` for bridged rooms. When the full title does not fit in
/// `max_width`, the room name is shortened first so ` · via …` stays visible.
pub(super) fn timeline_title(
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

#[cfg(test)]
mod tests;
