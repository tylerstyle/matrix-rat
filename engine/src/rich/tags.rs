//! HTML taken apart: a text cut into its tags and what stands between them, and what is read of a
//! tag: an attribute, a colour, the language of a block of code, and whether a picture is a custom
//! emoji. Nothing here knows what a tag means; that is in `builder.rs`.
//!
//! It reads whatever somebody sent, whole or broken: what is no tag is text.

use super::EMOTICON_PLACEHOLDER;
use crate::text::{is_blank, sanitize_line, truncate};

/// A custom emoji as text: its `:shortcode:` from the `alt` or `title` the sender gave,
/// cleaned like all message text and kept short.
/// Whether an `<img>` is a custom emoji. The mark for it (`data-mx-emoticon`) does not
/// survive the SDK's cleaning of received HTML, so a name of the form `:shortcode:` in
/// `alt` or `title` counts as well: that is how every client writes them.
pub(crate) fn is_emoticon(attributes: &str) -> bool {
    attribute(attributes, "data-mx-emoticon").is_some()
        || ["alt", "title"].into_iter().any(|attr| {
            attribute(attributes, attr).is_some_and(|raw| {
                let name = decode_entities(raw);
                let name = name.trim();
                name.strip_prefix(':')
                    .and_then(|name| name.strip_suffix(':'))
                    .is_some_and(|inner| {
                        !inner.is_empty()
                            && !inner.contains(|c: char| c == ':' || c.is_whitespace())
                    })
            })
        })
}

pub(super) fn emoticon_label(attributes: &str) -> String {
    let name = ["alt", "title"].into_iter().find_map(|attr| {
        let raw = decode_entities(attribute(attributes, attr)?);
        let name = sanitize_line(&raw);
        let name: String = name
            .trim()
            .trim_matches(':')
            .trim()
            .chars()
            .take(64)
            .collect();
        (!is_blank(&name)).then(|| truncate(&name, 32))
    });
    match name {
        Some(name) => format!(":{name}:"),
        None => EMOTICON_PLACEHOLDER.to_owned(),
    }
}

#[derive(PartialEq)]
pub(super) enum Token<'a> {
    Open(String, &'a str),
    Close(String),
    Text(&'a str),
}

/// Hand-written: tags, attributes and text are the message's.
impl std::fmt::Debug for Token<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(..) => f.write_str("Open"),
            Self::Close(_) => f.write_str("Close"),
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
        }
    }
}

pub(super) fn tokenize(html: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        let Some((text, after)) = rest.split_once('<') else {
            tokens.push(Token::Text(rest));
            break;
        };
        // A `<` that does not start a tag is text.
        let is_tag = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let Some((inside, behind)) = after.split_once('>').filter(|_| is_tag) else {
            // The text with its `<`, which is one byte.
            tokens.push(Token::Text(rest.get(..=text.len()).unwrap_or(rest)));
            rest = after;
            continue;
        };
        if !text.is_empty() {
            tokens.push(Token::Text(text));
        }
        rest = behind;
        if inside.starts_with('!') {
            continue;
        }
        if let Some(name) = inside.strip_prefix('/') {
            tokens.push(Token::Close(name.trim().to_ascii_lowercase()));
            continue;
        }
        let inside = inside.trim_end_matches('/');
        let (name, attributes) = inside
            .find(char::is_whitespace)
            .and_then(|at| inside.split_at_checked(at))
            .unwrap_or((inside, ""));
        tokens.push(Token::Open(name.to_ascii_lowercase(), attributes));
    }
    tokens
}

/// The value of `name` in a tag's attribute text; `Some("")` for a bare attribute.
pub(crate) fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attributes;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let key_end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (key, after_key) = rest.split_at_checked(key_end)?;
        rest = after_key.trim_start();
        let value = if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            // Up to the closing quote, or to the next space; the loop's `trim_start` takes
            // what is left of the spaces.
            let (value, behind) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let body = after.strip_prefix(quote).unwrap_or(after);
                    body.split_once(quote).unwrap_or((body, ""))
                }
                _ => after.split_once(char::is_whitespace).unwrap_or((after, "")),
            };
            rest = behind;
            value
        } else {
            ""
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
}

pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        // `after` starts behind the `&`; a name is at most nine bytes before its `;`.
        let end = after.find(';').filter(|e| *e < 10);
        let decoded = end.and_then(|end| {
            let name = after.get(..end)?;
            let ch = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => {
                    let code = match name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => name.strip_prefix('#')?.parse().ok()?,
                    };
                    char::from_u32(code).filter(|c| !c.is_control())?
                }
            };
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = after.get(end + 1..).unwrap_or_default();
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn parse_color(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// The language tag of a `class="language-rust"` attribute: short, and only characters
/// a language name has, so it is safe to show.
pub(super) fn language(class: &str) -> Option<String> {
    let tag = class
        .split_whitespace()
        .find_map(|c| c.strip_prefix("language-"))?;
    let tag: String = tag.chars().take(24).collect();
    (!tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '+' | '-' | '#' | '.' | '_')))
    .then_some(tag)
}

#[cfg(test)]
mod tests;
