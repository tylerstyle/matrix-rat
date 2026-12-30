//! A message without HTML: its lines as they are, with the web, `matrix:` and `geo:` addresses in
//! them made links. Which `geo:` addresses are taken at all is checked here for formatted messages,
//! too.
//!
//! Whether a link leads where its text says is the subject of `links.rs`.

use super::{Format, Rich, RichLine, Segment};
use crate::text::sanitize;

impl Rich {
    /// Plain text: one line per line, no styling, but web and `matrix:` addresses
    /// become links.
    pub fn plain(text: &str) -> Rich {
        let text = sanitize(text);
        let mut rich = Rich::default();
        for line in text.split('\n') {
            let mut segments = Vec::new();
            let mut rest = line;
            while let Some((start, scheme_len)) = find_plain_link(rest)
                && let Some((before, tail)) = rest.split_at_checked(start)
            {
                let word = tail.split(char::is_whitespace).next().unwrap_or(tail);
                // Punctuation that ends the sentence is not part of the address.
                let url = word.trim_end_matches(LINK_TRAILERS);
                if url.len() <= scheme_len {
                    // Just the scheme: not a link.
                    let Some((text, after)) = rest.split_at_checked(start + word.len().max(1))
                    else {
                        break;
                    };
                    segments.push(Segment {
                        text: text.to_owned(),
                        format: Format::default(),
                    });
                    rest = after;
                    continue;
                }
                if !before.is_empty() {
                    segments.push(Segment {
                        text: before.to_owned(),
                        format: Format::default(),
                    });
                }
                segments.push(Segment {
                    text: url.to_owned(),
                    format: Format {
                        link: Some(rich.links.len()),
                        ..Format::default()
                    },
                });
                rich.links.push(url.to_owned());
                // The address is where `tail` starts, so its end is a character's.
                rest = tail.get(url.len()..).unwrap_or_default();
            }
            if !rest.is_empty() || segments.is_empty() {
                segments.push(Segment {
                    text: rest.to_owned(),
                    format: Format::default(),
                });
            }
            rich.lines.push(RichLine {
                segments,
                ..RichLine::default()
            });
        }
        rich
    }
}

/// What ends a sentence after an address in plain text, and so is not part of it.
const LINK_TRAILERS: [char; 9] = ['.', ',', ';', ':', '!', '?', ')', '\'', '"'];

/// The longest `geo:` address taken. Real ones (coordinates and a few parameters) are far
/// shorter; a longer one is refused before it is read, so a plain body of `geo:;geo:;…`
/// costs one pass over its text, not a pass per `geo:` in it.
const GEO_MAX: usize = 256;

/// Checks an RFC 5870 `geo:` URI so only safe, syntactically valid coordinates
/// with no whitespace, control characters, or shell-special markup become links.
pub fn safe_geo_uri(s: &str) -> bool {
    if s.len() > GEO_MAX {
        return false;
    }
    let Some(rest) = s.strip_prefix("geo:") else {
        return false;
    };
    if rest.is_empty()
        || rest.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '\\' | '`')
        })
    {
        return false;
    }
    let mut parts = rest.split(';');
    let Some(coords) = parts.next() else {
        return false;
    };
    let mut nums = coords.split(',');
    let (Some(lat_s), Some(lon_s)) = (nums.next(), nums.next()) else {
        return false;
    };
    let alt_s = nums.next();
    if nums.next().is_some() {
        return false;
    }
    let valid_coord_str = |v: &str| {
        !v.is_empty()
            && v.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'))
    };
    if !valid_coord_str(lat_s) || !valid_coord_str(lon_s) {
        return false;
    }
    let (Ok(lat), Ok(lon)) = (lat_s.parse::<f64>(), lon_s.parse::<f64>()) else {
        return false;
    };
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return false;
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return false;
    }
    if let Some(alt_s) = alt_s {
        if !valid_coord_str(alt_s) {
            return false;
        }
        let Ok(alt) = alt_s.parse::<f64>() else {
            return false;
        };
        if !alt.is_finite() {
            return false;
        }
    }
    for param in parts {
        let Some((name, value)) = param.split_once('=') else {
            return false;
        };
        if name.is_empty()
            || value.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b'%'))
        {
            return false;
        }
    }
    true
}

/// Where the first address in `rest` starts, and the length of its scheme, in one pass
/// forward: a body with many addresses, or many `geo:` that are none, is not read again
/// from its start for each of them. `matrix:` and `geo:` start only at the start of a
/// word; web addresses anywhere.
fn find_plain_link(rest: &str) -> Option<(usize, usize)> {
    // The word (up to whitespace) the last `geo:` was in: where it ends, and where the
    // punctuation at its end starts. Every `geo:` in one word ends there.
    let mut word: Option<(usize, usize)> = None;
    for (pos, byte) in rest.bytes().enumerate() {
        if !matches!(byte, b'h' | b'm' | b'g') {
            continue;
        }
        // An ASCII byte always starts a character: `pos` is a boundary.
        let Some(tail) = rest.get(pos..) else {
            continue;
        };
        if let Some(scheme) = ["https://", "http://"]
            .into_iter()
            .find(|scheme| tail.starts_with(scheme))
        {
            return Some((pos, scheme.len()));
        }
        let starts_word = rest
            .get(..pos)
            .and_then(|head| head.chars().next_back())
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'));
        if !starts_word {
            continue;
        }
        if tail.starts_with("matrix:") {
            return Some((pos, "matrix:".len()));
        }
        if !tail.starts_with("geo:") {
            continue;
        }
        let trimmed = match word {
            Some((end, trimmed)) if pos < end => trimmed,
            _ => {
                let end = pos + tail.find(char::is_whitespace).unwrap_or(tail.len());
                let trimmed = rest
                    .get(..end)
                    .map_or(end, |text| text.trim_end_matches(LINK_TRAILERS).len());
                word = Some((end, trimmed));
                trimmed
            }
        };
        // `safe_geo_uri` refuses a long one at once, by its length.
        if rest.get(pos..trimmed).is_some_and(safe_geo_uri) {
            return Some((pos, "geo:".len()));
        }
    }
    None
}

#[cfg(test)]
mod tests;
