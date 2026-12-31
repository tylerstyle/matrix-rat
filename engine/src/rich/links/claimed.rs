//! What the text of a link says: the addresses in it ([`extract_claimed`]). Letters that cannot be
//! seen are left out, and letters that look like a dot, a colon or a slash are read as one. The
//! text is taken apart at spaces, and a word that is no address as it stands at commas and the like
//! and at colons, too. Brackets and quotes around an address are taken off.
//!
//! The text is anybody's and may be long, so the test here counts that the work grows with its
//! length and no faster.

use url::Url;

use super::address::{parse_bare_host, parse_email_address};
use crate::rich::safe_geo_uri;

/// Schemes other than the five accepted in `href` that still mark link text as an
/// address when written explicitly with `://`.
const OTHER_URL_SCHEMES: &[&str] = &[
    "ftp://", "ftps://", "sftp://", "ssh://", "ws://", "wss://", "irc://", "ircs://", "xmpp://",
    "file://",
];

pub(super) enum Claimed {
    Http {
        /// `Some(true)` for `https://`, `Some(false)` for `http://`, `None` for bare host.
        https: Option<bool>,
        host: String,
        /// Explicit port in the text (non-default when a scheme was given, or any explicit
        /// `:port` on a schemeless host).
        explicit_port: Option<u16>,
        has_userinfo: bool,
    },
    Mailto(String),
    Matrix(String),
    Geo(String),
    OtherScheme,
}

pub(super) fn extract_claimed(text: &str) -> Vec<Claimed> {
    let cleaned: String = text
        .chars()
        .filter(|&c| !is_invisible_link_char(c))
        .map(normalize_link_char)
        .collect();
    let mut out = Vec::new();
    for raw in cleaned.split_whitespace() {
        let tok = trim_token_wrappers(raw);
        if tok.is_empty() {
            continue;
        }
        if let Some(item) = parse_token(tok) {
            out.push(item);
            continue;
        }
        let mut split_delim = false;
        for piece in tok.split(['|', ',', ';', '\u{ff0c}', '\u{ff1b}', '\u{ff5c}']) {
            if piece.len() != tok.len() {
                split_delim = true;
            }
            let piece = trim_token_wrappers(piece);
            if piece.is_empty() {
                continue;
            }
            if split_delim && let Some(item) = parse_token(piece) {
                out.push(item);
                continue;
            }
            let subs = split_colon_pieces(piece);
            let split_colon =
                subs.len() > 1 || subs.first().is_some_and(|sub| sub.len() != piece.len());
            for sub in subs {
                let sub = trim_token_wrappers(sub);
                if sub.is_empty() {
                    continue;
                }
                if split_colon && let Some(item) = parse_token(sub) {
                    out.push(item);
                } else if let Some(embedded) = find_embedded_scheme(sub)
                    && let Some(item) = parse_explicit_scheme(embedded)
                {
                    out.push(item);
                }
            }
        }
    }
    out
}

/// Splits `piece` in a single linear pass at `:` separators outside `[...]` brackets that
/// are neither followed by `//` (URL scheme) nor by a port (`digits` until end, `/`, `?`,
/// or `#`). Once a sub-piece looks like an address with a path/query/fragment (a `.`, `://`,
/// or `[` before `/`, `?`, or `#`), the remainder stays intact as one last sub-piece so
/// paths containing `:` (e.g. `Login:a.example/x:y.com`) are not split. Also stops when the
/// tail starts with a Matrix sigil (`@`, `#`, `!`, `$`) or a colon-delimited URI scheme
/// (`mailto:`, `matrix:`, `geo:`).
fn split_colon_pieces(piece: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = piece;
    loop {
        rest = trim_leading_wrappers(rest);
        if rest.is_empty() {
            break;
        }
        if rest.starts_with(['@', '#', '!', '$'])
            || starts_with_ignore_ascii_case(rest, "mailto:")
            || starts_with_ignore_ascii_case(rest, "matrix:")
            || starts_with_ignore_ascii_case(rest, "geo:")
        {
            out.push(rest);
            break;
        }
        let mut depth = 0usize;
        let mut has_host_hint = false;
        let mut has_path = false;
        let mut skip_scheme_slashes = 0u8;
        let mut split = None;
        for (idx, ch) in rest.char_indices() {
            if skip_scheme_slashes > 0 {
                skip_scheme_slashes -= 1;
                continue;
            }
            match ch {
                '[' => {
                    depth += 1;
                    has_host_hint = true;
                }
                ']' => depth = depth.saturating_sub(1),
                '.' if depth == 0 => has_host_hint = true,
                '/' | '?' | '#' if depth == 0 && has_host_hint => has_path = true,
                ':' if depth == 0 => {
                    if let Some((head, tail)) = rest.split_at_checked(idx)
                        && let Some(after) = tail.strip_prefix(':')
                    {
                        if after.starts_with("//") {
                            has_host_hint = true;
                            skip_scheme_slashes = 2;
                        } else if !is_port_prefix(after) {
                            if has_path {
                                break;
                            }
                            split = Some((head, after));
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        match split {
            Some((head, after)) => {
                out.push(head);
                rest = after;
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

fn is_port_prefix(after: &str) -> bool {
    let digits_end = after
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(after.len());
    if digits_end == 0 {
        return false;
    }
    matches!(
        after.as_bytes().get(digits_end),
        None | Some(b'/' | b'?' | b'#')
    )
}

fn normalize_link_char(c: char) -> char {
    match c {
        '\u{2024}' | '\u{fe52}' | '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
        '\u{ff1a}' | '\u{fe55}' | '\u{a789}' | '\u{2236}' => ':',
        '\u{2215}' | '\u{2044}' | '\u{ff0f}' | '\u{29f8}' => '/',
        _ => c,
    }
}

#[cfg(test)]
std::thread_local! {
    static PARSE_TOKEN_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn parse_token(tok: &str) -> Option<Claimed> {
    #[cfg(test)]
    PARSE_TOKEN_BYTES.with(|count| count.set(count.get() + tok.len()));
    if let Some(item) = parse_explicit_scheme(tok) {
        return Some(item);
    }
    if !tok.starts_with(|c: char| {
        matches!(
            c,
            '@' | '#' | '!' | '$' | '+' | '/' | '.' | '~' | '-' | '_' | ':'
        )
    }) {
        if let Some(email) = parse_email_address(tok) {
            return Some(Claimed::Mailto(email));
        }
        if let Some(host) = parse_bare_host(tok) {
            return Some(host);
        }
    }
    None
}

fn parse_explicit_scheme(tok: &str) -> Option<Claimed> {
    if starts_with_ignore_ascii_case(tok, "https://")
        || starts_with_ignore_ascii_case(tok, "http://")
    {
        let url = Url::parse(tok).ok()?;
        let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let https = url.scheme() == "https";
        let has_userinfo = !url.username().is_empty() || url.password().is_some();
        return Some(Claimed::Http {
            https: Some(https),
            host,
            explicit_port: url.port(),
            has_userinfo,
        });
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(tok, "mailto:") {
        if rest.is_empty() {
            return None;
        }
        let addrs = rest.split_once('?').map_or(rest, |(a, _)| a);
        let normalized = parse_email_address(addrs).unwrap_or_else(|| rest.to_ascii_lowercase());
        return Some(Claimed::Mailto(normalized));
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(tok, "matrix:") {
        if rest.is_empty() {
            return None;
        }
        let base = rest
            .split_once(['?', '#'])
            .map_or(rest, |(head, _)| head)
            .to_owned();
        return Some(Claimed::Matrix(base));
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(tok, "geo:") {
        let lower = format!("geo:{rest}");
        if safe_geo_uri(&lower) {
            let coords = rest
                .split_once(';')
                .map_or(rest, |(head, _)| head)
                .to_owned();
            return Some(Claimed::Geo(coords));
        }
        return None;
    }
    if OTHER_URL_SCHEMES
        .iter()
        .any(|scheme| strip_prefix_ignore_ascii_case(tok, scheme).is_some_and(|r| !r.is_empty()))
    {
        return Some(Claimed::OtherScheme);
    }
    None
}

/// Finds an explicit scheme glued after a non-alphanumeric separator (e.g.
/// `URL:https://bank.example` or `→https://bank.example`). Only called when the token
/// itself did not parse as a URL, email, or schemeless host.
fn find_embedded_scheme(tok: &str) -> Option<&str> {
    let lower = tok.to_ascii_lowercase();
    for scheme in ["https://", "http://", "mailto:", "matrix:", "geo:"] {
        if let Some(at) = lower.find(scheme)
            && at > 0
            && tok
                .get(..at)
                .and_then(|head| head.chars().next_back())
                .is_some_and(|c| !c.is_ascii_alphanumeric())
        {
            return tok.get(at..);
        }
    }
    None
}

fn trim_leading_wrappers(mut s: &str) -> &str {
    loop {
        let before = s;
        s = s.trim_start_matches(|c: char| {
            matches!(
                c,
                '(' | '{' | '<' | '"' | '\'' | '`' | '«' | '‹' | '“' | '‘'
            )
        });
        if let Some(after) = s.strip_prefix('[')
            && !looks_like_bracketed_ipv6(s)
        {
            s = after;
        }
        if s == before {
            return s;
        }
    }
}

fn trim_token_wrappers(mut s: &str) -> &str {
    loop {
        let before = s;
        s = trim_leading_wrappers(s);
        s = s.trim_end_matches(|c: char| {
            matches!(
                c,
                ')' | '}'
                    | '>'
                    | '"'
                    | '\''
                    | '`'
                    | '»'
                    | '›'
                    | '”'
                    | '’'
                    | '.'
                    | ','
                    | ';'
                    | ':'
                    | '!'
                    | '?'
            )
        });
        if let Some(before_bracket) = s.strip_suffix(']')
            && !looks_like_bracketed_ipv6(s)
        {
            s = before_bracket;
        }
        if s == before {
            return s;
        }
    }
}

fn looks_like_bracketed_ipv6(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('[') else {
        return false;
    };
    let mut has_colon = false;
    for b in rest.bytes().take(48) {
        if b == b']' {
            return has_colon;
        }
        if b == b':' {
            has_colon = true;
        } else if !b.is_ascii_hexdigit() && b != b'.' {
            return false;
        }
    }
    false
}

fn is_invisible_link_char(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2060}'..='\u{2064}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e01ef}'
    )
}

pub(super) fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if starts_with_ignore_ascii_case(s, prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::PARSE_TOKEN_BYTES;
    use crate::rich::from_html;
    use crate::rich::links::tests::line_texts;

    #[test]
    fn colon_splitting_stays_linear_on_long_tokens() {
        let count_bytes = |html: &str| -> (Vec<String>, usize) {
            PARSE_TOKEN_BYTES.with(|count| count.set(0));
            let lines = line_texts(&from_html(html));
            let bytes = PARSE_TOKEN_BYTES.with(std::cell::Cell::get);
            (lines, bytes)
        };

        for piece in ["a:", "a.b:", "(a:"] {
            let one_text = format!("{piece}bank.com");
            let (one_lines, _) = count_bytes(&format!(
                r#"<a href="https://other.example">{one_text}</a>"#
            ));
            assert_eq!(one_lines, [format!("{one_text} (other.example)")]);

            let mid_text = format!("{}bank.com", piece.repeat(2_000));
            let (mid_lines, mid_bytes) = count_bytes(&format!(
                r#"<a href="https://other.example">{mid_text}</a>"#
            ));
            assert_eq!(mid_lines, [format!("{mid_text} (other.example)")]);

            let big_text = format!("{}bank.com", piece.repeat(4_000));
            let (big_lines, big_bytes) = count_bytes(&format!(
                r#"<a href="https://other.example">{big_text}</a>"#
            ));
            assert_eq!(big_lines, [format!("{big_text} (other.example)")]);

            assert!(
                mid_bytes <= mid_text.len() * 3,
                "{piece} (2000): parsed {mid_bytes} bytes for {} input bytes",
                mid_text.len()
            );
            assert!(
                big_bytes <= big_text.len() * 3,
                "{piece} (4000): parsed {big_bytes} bytes for {} input bytes",
                big_text.len()
            );
            assert!(
                big_bytes < mid_bytes * 3,
                "{piece}: expected linear scaling (2000 -> {mid_bytes}, 4000 -> {big_bytes})"
            );
        }

        // Glued address with a colon inside its path stays whole and does not false-positive.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://a.example/x:y.com">Login:a.example/x:y.com</a>"#
            )),
            ["Login:a.example/x:y.com"]
        );
        // Non-host slash prefix before a colon still splits and catches the address.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">foo/bar:bank.com</a>"#
            )),
            ["foo/bar:bank.com (other.example)"]
        );
        // Many unclosed brackets stay linear and still catch a trailing address.
        let brackets = format!("{}bank.com", "[".repeat(4_000));
        let (lines, bytes) = count_bytes(&format!(
            r#"<a href="https://other.example">{brackets}</a>"#
        ));
        assert_eq!(lines, [format!("{brackets} (other.example)")]);
        assert!(bytes <= brackets.len() * 3);
    }
}
