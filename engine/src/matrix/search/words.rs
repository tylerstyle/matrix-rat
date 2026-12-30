//! The words that are searched for, and the piece of a long message that is shown around them.

use unicode_segmentation::UnicodeSegmentation;

const MAX_SNIPPET_CHARS: usize = 400;

/// Strips Tantivy query-parser syntax punctuation so partial quotes, parentheses, or URL
/// colons still work as plain-term queries when the strict parser rejects them.
#[cfg(any(not(target_family = "wasm"), test))]
pub(crate) fn sanitize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut prev_space = true;
    for ch in query.chars() {
        let syntax = matches!(
            ch,
            '+' | '-'
                | '&'
                | '|'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '"'
                | '~'
                | '*'
                | '?'
                | ':'
                | '\\'
                | '/'
        );
        if syntax || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Flattens `text` to one safe line, keeping a bounded window centered on the first match
/// when a long message exceeds `MAX_SNIPPET_CHARS`.
pub(crate) fn window_snippet(text: &str, query: &str) -> String {
    let line = crate::text::sanitize_line(text);
    let trimmed = line.trim();
    let total = trimmed.graphemes(true).count();
    if total <= MAX_SNIPPET_CHARS {
        return trimmed.to_owned();
    }

    let match_byte = first_term_match_span(trimmed, query).map_or(0, |(start, _)| start);
    let mut start_grapheme = trimmed[..match_byte].graphemes(true).count();
    let half = MAX_SNIPPET_CHARS / 2;
    start_grapheme = start_grapheme
        .saturating_sub(half)
        .min(total.saturating_sub(MAX_SNIPPET_CHARS));
    let end_grapheme = (start_grapheme + MAX_SNIPPET_CHARS).min(total);

    let mut out = String::new();
    if start_grapheme > 0 {
        out.push('…');
    }
    for g in trimmed
        .graphemes(true)
        .skip(start_grapheme)
        .take(end_grapheme - start_grapheme)
    {
        out.push_str(g);
    }
    if end_grapheme < total {
        out.push('…');
    }
    out
}

pub(crate) fn first_term_match_span(text: &str, query: &str) -> Option<(usize, usize)> {
    let lower_text = text.to_lowercase();
    query_terms(query)
        .into_iter()
        .filter_map(|term| {
            let lower_term = term.to_lowercase();
            let byte = lower_text.find(&lower_term)?;
            let start = floor_char_in(text, &lower_text, byte)?;
            let end = floor_char_in(text, &lower_text, byte + lower_term.len())?;
            (start < end && end <= text.len()).then_some((start, end))
        })
        .min_by_key(|&(start, _)| start)
}

fn floor_char_in(orig: &str, lower: &str, lower_byte: usize) -> Option<usize> {
    // Only exact ASCII/identical scalar byte alignment guarantees 1:1 offset; fall back to
    // counting lowercase chars to stay panic-free on casefold length changes (e.g. 'ß' / 'İ').
    if orig.len() == lower.len() && orig.is_char_boundary(lower_byte) {
        return Some(lower_byte);
    }
    let prefix = lower.get(..lower_byte)?;
    let char_idx = prefix.chars().count();
    Some(
        orig.char_indices()
            .nth(char_idx)
            .map_or(orig.len(), |(byte, _)| byte),
    )
}

pub(crate) fn query_terms(query: &str) -> Vec<&str> {
    query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '+' | '-' | '!' | '*' | '?'
                )
            })
        })
        .filter(|w| !w.is_empty() && !matches!(*w, "AND" | "OR" | "NOT"))
        .collect()
}

#[cfg(test)]
mod tests;
