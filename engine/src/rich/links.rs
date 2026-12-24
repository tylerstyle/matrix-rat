//! Shows a link's real destination inline when its visible text names a different
//! address or host, or when an HTTP(S) `href` carries embedded userinfo.

use unicode_segmentation::UnicodeSegmentation;
use url::{Host, Url};

use super::{Format, MAX_TABLE_CELL_BYTES, Rich, Segment, safe_geo_uri};
use crate::text::{sanitize_line, width};

/// Maximum display width and UTF-8 byte length of an inline destination note.
const MAX_HINT_WIDTH: usize = 64;
const MAX_HINT_BYTES: usize = 256;

/// Common web TLDs recognised in bare, schemeless host names (no `https://`, `www.`,
/// `/path`, or `:port`). Kept sorted for binary search. Excludes TLDs that collide
/// heavily with code/document file names and identifiers (such as `.rs`, `.md`, `.sh`,
/// `.py`, `.so`, `.zip`, `.mov`, `.id`, `.is`, `.cc`); those are still checked whenever
/// written with a scheme, `www.`, `/path`, or `:port`.
const COMMON_BARE_TLDS: &[&str] = &[
    "ae",
    "ai",
    "app",
    "ar",
    "at",
    "au",
    "bank",
    "be",
    "bg",
    "biz",
    "blog",
    "br",
    "ca",
    "ch",
    "chat",
    "cl",
    "cloud",
    "cn",
    "co",
    "com",
    "cz",
    "de",
    "dev",
    "dk",
    "edu",
    "ee",
    "eg",
    "email",
    "es",
    "eu",
    "example",
    "fi",
    "finance",
    "fr",
    "gg",
    "gov",
    "gr",
    "hk",
    "hr",
    "hu",
    "ie",
    "il",
    "in",
    "info",
    "int",
    "invalid",
    "io",
    "it",
    "jp",
    "ke",
    "kr",
    "link",
    "live",
    "localhost",
    "lt",
    "lu",
    "lv",
    "me",
    "mil",
    "money",
    "mx",
    "name",
    "net",
    "news",
    "ng",
    "nl",
    "no",
    "nz",
    "online",
    "org",
    "page",
    "pay",
    "ph",
    "pk",
    "pl",
    "pro",
    "pt",
    "ro",
    "ru",
    "sa",
    "se",
    "security",
    "services",
    "sg",
    "shop",
    "si",
    "site",
    "sk",
    "social",
    "software",
    "solutions",
    "space",
    "store",
    "support",
    "systems",
    "tech",
    "test",
    "th",
    "to",
    "today",
    "tr",
    "tv",
    "tw",
    "ua",
    "uk",
    "us",
    "vn",
    "wiki",
    "world",
    "xyz",
    "za",
];

/// Common internationalised top-level domains (punycode form), kept sorted for binary
/// search. Used for bare, schemeless host names so ordinary non-ASCII prose with periods
/// (e.g. `и т.д.`, `π.χ.`, `点击这里。谢谢`) is not misclassified as a domain.
const COMMON_BARE_IDN_TLDS: &[&str] = &[
    "xn--3e0b707e",      // .한국
    "xn--55qx5d",        // .公司
    "xn--80ao21a",       // .қаз
    "xn--80asehdb",      // .онлайн
    "xn--80aswg",        // .сайт
    "xn--90a3ac",        // .срб
    "xn--90ae",          // .бг
    "xn--90ais",         // .бел
    "xn--c1avg",         // .орг
    "xn--e1a4c",         // .ею
    "xn--fiqs8s",        // .中国
    "xn--fiqz9s",        // .中國
    "xn--h2brj9c",       // .भारत
    "xn--io0a7i",        // .网络
    "xn--j1amh",         // .укр
    "xn--j6w193g",       // .香港
    "xn--kprw13d",       // .台湾
    "xn--kpry57d",       // .台灣
    "xn--mgba3a4f16a",   // .ایران
    "xn--mgberp4a5d4ar", // .السعودية
    "xn--o3cw4h",        // .ไทย
    "xn--p1acf",         // .рус
    "xn--p1ai",          // .рф
    "xn--q9jyb4c",       // .みんな
    "xn--qxa6a",         // .ευ
    "xn--qxam",          // .ελ
    "xn--wgbh1c",        // .مصر
];

/// Schemes other than the five accepted in `href` that still mark link text as an
/// address when written explicitly with `://`.
const OTHER_URL_SCHEMES: &[&str] = &[
    "ftp://", "ftps://", "sftp://", "ssh://", "ws://", "wss://", "irc://", "ircs://", "xmpp://",
    "file://",
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LinkPos {
    Line {
        line: usize,
        seg: usize,
    },
    TableCell {
        table: usize,
        row: usize,
        cell: usize,
        line: usize,
        seg: usize,
    },
}

impl LinkPos {
    fn same_line(self, other: Self) -> bool {
        match (self, other) {
            (Self::Line { line: a, .. }, Self::Line { line: b, .. }) => a == b,
            (
                Self::TableCell {
                    table: t1,
                    row: r1,
                    cell: c1,
                    line: l1,
                    ..
                },
                Self::TableCell {
                    table: t2,
                    row: r2,
                    cell: c2,
                    line: l2,
                    ..
                },
            ) => (t1, r1, c1, l1) == (t2, r2, c2, l2),
            _ => false,
        }
    }
}

struct LinkLine {
    /// Combined visible text of this link on this line.
    text: String,
    /// True if any segment of this link on this line sits inside a spoiler.
    spoiler: bool,
    /// Position of the last segment belonging to this link on this line.
    last: LinkPos,
}

#[derive(Default)]
struct LinkUse {
    /// Lines touched by this link, in document order.
    lines: Vec<LinkLine>,
}

enum LinkTarget {
    Http {
        https: bool,
        host: String,
        port: u16,
        /// Non-default port, if present in the `href`.
        explicit_port: Option<u16>,
        has_userinfo: bool,
    },
    Mailto {
        /// Normalised `local@host` when there is a single recipient and no extra
        /// `to`/`cc`/`bcc` query header.
        address: Option<String>,
        display: String,
    },
    Matrix {
        /// Base `matrix:` URI without `?query` or `#fragment`.
        base: String,
        display: String,
    },
    Geo {
        /// Coordinate part before any `;` parameters.
        coords: String,
        display: String,
    },
    Other {
        raw: String,
    },
}

enum Claimed {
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

impl LinkTarget {
    fn parse(href: &str) -> Self {
        if href.starts_with("https://") || href.starts_with("http://") {
            let Ok(url) = Url::parse(href) else {
                return Self::Other {
                    raw: href.to_owned(),
                };
            };
            let Some(host) = url.host_str() else {
                return Self::Other {
                    raw: href.to_owned(),
                };
            };
            let https = url.scheme() == "https";
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            let port = url
                .port_or_known_default()
                .unwrap_or(if https { 443 } else { 80 });
            let explicit_port = url.port();
            let has_userinfo = !url.username().is_empty() || url.password().is_some();
            return Self::Http {
                https,
                host,
                port,
                explicit_port,
                has_userinfo,
            };
        }
        if let Some(rest) = href.strip_prefix("mailto:") {
            let (addrs, query) = rest
                .split_once('?')
                .map_or((rest, None), |(a, q)| (a, Some(q)));
            let has_extra_recipient = query.is_some_and(|q| {
                q.split('&').any(|pair| {
                    let key = pair.split_once('=').map_or(pair, |(k, _)| k);
                    key.eq_ignore_ascii_case("to")
                        || key.eq_ignore_ascii_case("cc")
                        || key.eq_ignore_ascii_case("bcc")
                })
            });
            let address = if !has_extra_recipient && !addrs.contains(',') {
                parse_email_address(addrs)
            } else {
                None
            };
            let display = if has_extra_recipient || addrs.is_empty() {
                href.to_owned()
            } else {
                format!("mailto:{addrs}")
            };
            return Self::Mailto { address, display };
        }
        if let Some(rest) = href.strip_prefix("matrix:") {
            let base = rest
                .split_once(['?', '#'])
                .map_or(rest, |(head, _)| head)
                .to_owned();
            let display = format!("matrix:{base}");
            return Self::Matrix { base, display };
        }
        if let Some(rest) = href.strip_prefix("geo:") {
            let coords = rest
                .split_once(';')
                .map_or(rest, |(head, _)| head)
                .to_owned();
            let display = format!("geo:{coords}");
            return Self::Geo { coords, display };
        }
        Self::Other {
            raw: href.to_owned(),
        }
    }

    /// True when the `href` itself conceals its host (embedded HTTP(S) userinfo) and
    /// should always show the real host even when the link text is plain prose.
    fn always_annotate(&self) -> bool {
        matches!(
            self,
            Self::Http {
                has_userinfo: true,
                ..
            }
        )
    }

    fn matches(&self, claimed: &Claimed) -> bool {
        match (self, claimed) {
            (
                Self::Http {
                    https: t_https,
                    host: t_host,
                    port: t_port,
                    explicit_port: t_explicit_port,
                    has_userinfo: t_userinfo,
                },
                Claimed::Http {
                    https: c_https,
                    host: c_host,
                    explicit_port: c_port,
                    has_userinfo: c_userinfo,
                },
            ) => {
                if *t_userinfo || *c_userinfo {
                    return false;
                }
                // `http://` -> `https://` upgrade is fine; `https://` -> `http://` is not.
                if *c_https == Some(true) && !*t_https {
                    return false;
                }
                if !hosts_match(c_host, t_host) {
                    return false;
                }
                match c_port {
                    None => t_explicit_port.is_none(),
                    Some(p) => *t_port == *p,
                }
            }
            (
                Self::Mailto {
                    address: Some(t), ..
                },
                Claimed::Mailto(c),
            ) => t == c,
            (Self::Matrix { base: t, .. }, Claimed::Matrix(c)) => t == c,
            (Self::Geo { coords: t, .. }, Claimed::Geo(c)) => t == c,
            _ => false,
        }
    }

    fn mismatch_label(&self, claimed: Option<&Claimed>) -> String {
        let raw = match self {
            Self::Http {
                https,
                host,
                port,
                explicit_port,
                ..
            } => {
                let show_scheme = (!*https
                    && matches!(
                        claimed,
                        Some(Claimed::Http {
                            https: Some(true),
                            ..
                        })
                    ))
                    || matches!(
                        claimed,
                        Some(
                            Claimed::Mailto(_)
                                | Claimed::Matrix(_)
                                | Claimed::Geo(_)
                                | Claimed::OtherScheme
                        )
                    )
                    || (!*https
                        && matches!(
                            claimed,
                            Some(Claimed::Http {
                                https: None,
                                host: c_host,
                                explicit_port: Some(443),
                                ..
                            }) if hosts_match(c_host, host)
                        ));
                let show_port = explicit_port.is_some()
                    || matches!(
                        claimed,
                        Some(Claimed::Http {
                            explicit_port: Some(_),
                            host: c_host,
                            ..
                        }) if hosts_match(c_host, host)
                    );
                let scheme = if show_scheme {
                    if *https { "https://" } else { "http://" }
                } else {
                    ""
                };
                if show_port {
                    format!("{scheme}{host}:{port}")
                } else {
                    format!("{scheme}{host}")
                }
            }
            Self::Mailto { display, .. }
            | Self::Matrix { display, .. }
            | Self::Geo { display, .. } => display.clone(),
            Self::Other { raw } => raw.clone(),
        };
        truncate_link_hint(&raw)
    }
}

/// Appends the real destination in muted text after any link whose visible text names a
/// different address or host, or whose HTTP(S) `href` carries embedded userinfo.
pub(super) fn annotate_mismatched(
    rich: &mut Rich,
    segments: &mut usize,
    max_segments: usize,
    exceeded: &mut bool,
) {
    if rich.links.is_empty() || *exceeded {
        return;
    }
    let mut uses: Vec<LinkUse> = (0..rich.links.len()).map(|_| LinkUse::default()).collect();
    for (line_idx, line) in rich.lines.iter().enumerate() {
        collect_line_uses(&line.segments, &mut uses, |seg| LinkPos::Line {
            line: line_idx,
            seg,
        });
    }
    for (table_idx, table) in rich.tables.iter().enumerate() {
        for (row_idx, row) in table.rows.iter().enumerate() {
            for (cell_idx, cell) in row.cells.iter().enumerate() {
                for (line_idx, line) in cell.lines.iter().enumerate() {
                    collect_line_uses(line, &mut uses, |seg| LinkPos::TableCell {
                        table: table_idx,
                        row: row_idx,
                        cell: cell_idx,
                        line: line_idx,
                        seg,
                    });
                }
            }
        }
    }

    let mut insertions: Vec<(LinkPos, usize, String, bool)> = Vec::new();
    for (link_idx, (href, usage)) in rich.links.iter().zip(uses.iter()).enumerate() {
        if usage.lines.is_empty() {
            continue;
        }
        let target = LinkTarget::parse(href);
        let chosen = usage.lines.iter().find_map(|entry| {
            let claimed = extract_claimed(&entry.text);
            let mismatch = claimed.into_iter().find(|item| !target.matches(item))?;
            Some((entry, target.mismatch_label(Some(&mismatch))))
        });
        let chosen = chosen.or_else(|| {
            target.always_annotate().then(|| {
                let first = usage
                    .lines
                    .iter()
                    .find(|entry| !entry.text.trim().is_empty())
                    .unwrap_or(&usage.lines[0]);
                (first, target.mismatch_label(None))
            })
        });
        if let Some((entry, label)) = chosen {
            insertions.push((entry.last, link_idx, label, entry.spoiler));
        }
    }

    if insertions.is_empty() {
        return;
    }
    // Insert from highest segment index downward so earlier indices on the same line stay valid.
    insertions.sort_by_key(|item| std::cmp::Reverse(item.0));

    for (pos, link_idx, label, spoiler) in insertions {
        let format = Format {
            muted: true,
            spoiler,
            ..Format::default()
        };
        match pos {
            LinkPos::Line { line, seg } => {
                if *segments >= max_segments {
                    *exceeded = true;
                    return;
                }
                let line_segs = &mut rich.lines[line].segments;
                let note = format_note(&line_segs[seg].text, &label);
                line_segs.insert(seg + 1, Segment { text: note, format });
                *segments += 1;
            }
            LinkPos::TableCell {
                table,
                row,
                cell,
                line,
                seg,
            } => {
                let cell = &mut rich.tables[table].rows[row].cells[cell];
                let cell_bytes: usize = cell
                    .lines
                    .iter()
                    .flatten()
                    .map(|segment| segment.text.len())
                    .sum();
                let note = format_note(&cell.lines[line][seg].text, &label);
                if cell_bytes + note.len() <= MAX_TABLE_CELL_BYTES {
                    if *segments >= max_segments {
                        *exceeded = true;
                        return;
                    }
                    cell.lines[line].insert(seg + 1, Segment { text: note, format });
                    *segments += 1;
                } else {
                    let ellipsis = "…";
                    let next_is_ellipsis = cell.lines[line]
                        .get(seg + 1)
                        .is_some_and(|segment| segment.text == ellipsis);
                    let plain_note = format!(" ({label})");
                    let extra = if next_is_ellipsis { 0 } else { ellipsis.len() };
                    let need = (cell_bytes + plain_note.len() + extra)
                        .saturating_sub(MAX_TABLE_CELL_BYTES);
                    let seg_len = cell.lines[line][seg].text.len();
                    if seg_len > need {
                        if *segments >= max_segments {
                            *exceeded = true;
                            return;
                        }
                        let keep = cell.lines[line][seg]
                            .text
                            .floor_char_boundary(seg_len - need);
                        cell.lines[line][seg].text.truncate(keep);
                        if next_is_ellipsis {
                            cell.lines[line].insert(
                                seg + 2,
                                Segment {
                                    text: plain_note,
                                    format,
                                },
                            );
                        } else {
                            cell.lines[line][seg].text.push_str(ellipsis);
                            cell.lines[line].insert(
                                seg + 1,
                                Segment {
                                    text: plain_note,
                                    format,
                                },
                            );
                        }
                        *segments += 1;
                    } else {
                        // Cell is packed with earlier text so no room remains for the note:
                        // disarm the mismatched link instead of exceeding the cell byte cap.
                        for cell_line in &mut cell.lines {
                            for segment in cell_line {
                                if segment.format.link == Some(link_idx) {
                                    segment.format.link = None;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_line_uses(line: &[Segment], uses: &mut [LinkUse], make_pos: impl Fn(usize) -> LinkPos) {
    let mut prev_link: Option<usize> = None;
    for (seg_idx, segment) in line.iter().enumerate() {
        if let Some(link_idx) = segment.format.link
            && let Some(usage) = uses.get_mut(link_idx)
        {
            let pos = make_pos(seg_idx);
            if let Some(current) = usage
                .lines
                .last_mut()
                .filter(|entry| entry.last.same_line(pos))
            {
                if !current.text.is_empty() && prev_link != Some(link_idx) {
                    current.text.push(' ');
                }
                current.text.push_str(&segment.text);
                current.spoiler |= segment.format.spoiler;
                current.last = pos;
            } else {
                usage.lines.push(LinkLine {
                    text: segment.text.clone(),
                    spoiler: segment.format.spoiler,
                    last: pos,
                });
            }
        }
        prev_link = segment.format.link;
    }
}

fn format_note(preceding: &str, label: &str) -> String {
    if preceding.ends_with(' ') {
        format!("({label}) ")
    } else {
        format!(" ({label})")
    }
}

fn extract_claimed(text: &str) -> Vec<Claimed> {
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

fn parse_bare_host(tok: &str) -> Option<Claimed> {
    let (authority, tail) = match tok.find(['/', '?', '#']) {
        Some(at) => tok.split_at_checked(at)?,
        None => (tok, ""),
    };
    if authority.is_empty()
        || authority.contains(['@', '\\'])
        || (authority.is_ascii() && !authority.starts_with('[') && !authority.contains('.'))
    {
        return None;
    }
    let (host_raw, explicit_port) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let (bracketed, after) = authority.split_at_checked(close + 1)?;
        let port = if after.is_empty() {
            None
        } else {
            let digits = after.strip_prefix(':')?;
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(digits.parse::<u16>().ok()?)
        };
        (bracketed, port)
    } else if let Some((h, port_raw)) = authority.split_once(':') {
        if port_raw.is_empty() || !port_raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (h, Some(port_raw.parse::<u16>().ok()?))
    } else {
        (authority, None)
    };
    if host_raw.is_empty() {
        return None;
    }
    let url = Url::parse(&format!("https://{authority}")).ok()?;
    if url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let has_slash = tail.starts_with('/');
    let has_port = explicit_port.is_some();
    match url.host()? {
        Host::Ipv4(ip) => {
            if (has_port || has_slash) && is_dotted_quad(host_raw) {
                Some(Claimed::Http {
                    https: None,
                    host: ip.to_string(),
                    explicit_port,
                    has_userinfo: false,
                })
            } else {
                None
            }
        }
        Host::Ipv6(ip) => Some(Claimed::Http {
            https: None,
            host: format!("[{ip}]"),
            explicit_port,
            has_userinfo: false,
        }),
        Host::Domain(domain) => {
            if domain.starts_with('.') {
                return None;
            }
            let host = domain.trim_end_matches('.');
            if !valid_domain_labels(host) {
                return None;
            }
            let is_www =
                host.starts_with("www.") && host.bytes().filter(|&b| b == b'.').count() >= 2;
            let tld = host.rsplit('.').next()?;
            let raw_tld = host_raw.trim_end_matches('.').rsplit('.').next()?;
            if has_port || has_slash || is_www || is_recognized_bare_tld(tld, raw_tld) {
                Some(Claimed::Http {
                    https: None,
                    host: host.to_owned(),
                    explicit_port,
                    has_userinfo: false,
                })
            } else {
                None
            }
        }
    }
}

fn parse_email_address(addr: &str) -> Option<String> {
    let (local, domain) = addr.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains(['@', '/', '\\', '?', '#', ':'])
        || local.starts_with('.')
        || local.ends_with('.')
        || !local.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'!'
                        | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'='
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'{'
                        | b'|'
                        | b'}'
                        | b'~'
                )
        })
    {
        return None;
    }
    let parsed = Url::parse(&format!("https://{domain}")).ok()?;
    if parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let Host::Domain(host) = parsed.host()? else {
        return None;
    };
    let host = host.trim_end_matches('.');
    if !valid_domain_labels(host) {
        return None;
    }
    Some(format!("{}@{}", local.to_ascii_lowercase(), host))
}

fn is_dotted_quad(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
            || part.parse::<u8>().is_err()
        {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn valid_domain_labels(host: &str) -> bool {
    let mut count = 0usize;
    let mut last = "";
    for label in host.split('.') {
        if label.is_empty()
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        count += 1;
        last = label;
    }
    count >= 2 && is_valid_tld(last)
}

fn is_valid_tld(tld: &str) -> bool {
    (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4 && tld.starts_with("xn--"))
}

fn is_recognized_bare_tld(tld: &str, raw_tld: &str) -> bool {
    if COMMON_BARE_TLDS.binary_search(&tld).is_ok()
        || COMMON_BARE_IDN_TLDS.binary_search(&tld).is_ok()
    {
        return true;
    }
    if !tld.starts_with("xn--") {
        return false;
    }
    // Literal ASCII punycode typed directly is never ordinary prose.
    if starts_with_ignore_ascii_case(raw_tld, "xn--") {
        return true;
    }
    // Mixed ASCII + non-Latin letters in one TLD label (e.g. `bank.сom`, `bank.dе`) never
    // appear in natural prose, while allowing normal Latin diacritics (`Hallo.Über`).
    let has_ascii_alpha = raw_tld.chars().any(|c| c.is_ascii_alphabetic());
    let has_non_latin = raw_tld.chars().any(is_non_latin_non_ascii);
    if has_ascii_alpha && has_non_latin {
        return true;
    }
    // Common bare TLD (3+ letters) written wholly in look-alike letters (e.g. `bank.сом`,
    // keeping short native words such as `что.то` quiet).
    if let Some(folded) = fold_confusable_tld(raw_tld)
        && folded.len() >= 3
        && COMMON_BARE_TLDS.binary_search(&folded.as_str()).is_ok()
    {
        return true;
    }
    false
}

fn is_non_latin_non_ascii(c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    let is_latin = matches!(
        c,
        '\u{00c0}'..='\u{00d6}'
            | '\u{00d8}'..='\u{00f6}'
            | '\u{00f8}'..='\u{024f}'
            | '\u{1e00}'..='\u{1eff}'
    );
    !is_latin
}

/// Maps common Cyrillic, Greek, fullwidth, and dotless-i look-alike characters to their
/// ASCII lowercase equivalent. Returns `None` if any character has no such look-alike.
fn fold_confusable_tld(raw_tld: &str) -> Option<String> {
    let mut out = String::with_capacity(raw_tld.len());
    for c in raw_tld.chars() {
        let mapped = match c {
            'a'..='z' => c,
            'A'..='Z' => c.to_ascii_lowercase(),
            '\u{ff21}'..='\u{ff3a}' => char::from_u32(c as u32 - 0xff21 + u32::from(b'a'))?,
            '\u{ff41}'..='\u{ff5a}' => char::from_u32(c as u32 - 0xff41 + u32::from(b'a'))?,
            // Cyrillic look-alikes
            '\u{0430}' | '\u{0410}' => 'a',
            '\u{0432}' | '\u{0412}' => 'b',
            '\u{0441}' | '\u{0421}' => 'c',
            '\u{0501}' | '\u{0500}' => 'd',
            '\u{0435}' | '\u{0415}' => 'e',
            '\u{0261}' => 'g',
            '\u{04bb}' | '\u{04ba}' | '\u{043d}' | '\u{041d}' => 'h',
            '\u{0456}' | '\u{0406}' | '\u{0131}' => 'i',
            '\u{0458}' | '\u{0408}' => 'j',
            '\u{043a}' | '\u{041a}' => 'k',
            '\u{04cf}' | '\u{04c0}' => 'l',
            '\u{043c}' | '\u{041c}' => 'm',
            '\u{043e}' | '\u{041e}' => 'o',
            '\u{0440}' | '\u{0420}' => 'p',
            '\u{051b}' | '\u{051a}' => 'q',
            '\u{0455}' | '\u{0405}' => 's',
            '\u{0442}' | '\u{0422}' => 't',
            '\u{0475}' | '\u{0474}' => 'v',
            '\u{051d}' | '\u{051c}' => 'w',
            '\u{0445}' | '\u{0425}' => 'x',
            '\u{0443}' | '\u{0423}' => 'y',
            // Greek look-alikes
            '\u{03b1}' | '\u{0391}' => 'a',
            '\u{03b2}' | '\u{0392}' => 'b',
            '\u{03f2}' | '\u{03f9}' => 'c',
            '\u{03b5}' | '\u{0395}' => 'e',
            '\u{0397}' => 'h',
            '\u{03b9}' | '\u{0399}' => 'i',
            '\u{03ba}' | '\u{039a}' => 'k',
            '\u{03bc}' | '\u{039c}' => 'm',
            '\u{039d}' => 'n',
            '\u{03bf}' | '\u{039f}' => 'o',
            '\u{03c1}' | '\u{03a1}' => 'p',
            '\u{03c4}' | '\u{03a4}' => 't',
            '\u{03c5}' | '\u{03a5}' => 'u',
            '\u{03bd}' => 'v',
            '\u{03c7}' | '\u{03a7}' => 'x',
            '\u{0396}' => 'z',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

fn hosts_match(a: &str, b: &str) -> bool {
    strip_single_www(a) == strip_single_www(b)
}

fn strip_single_www(host: &str) -> &str {
    host.strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(host)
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

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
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

fn truncate_link_hint(raw: &str) -> String {
    let clean = sanitize_line(raw);
    if width(&clean) <= MAX_HINT_WIDTH && clean.len() <= MAX_HINT_BYTES {
        return clean;
    }
    let ellipsis = '…';
    let max_width = MAX_HINT_WIDTH.saturating_sub(1);
    let max_bytes = MAX_HINT_BYTES.saturating_sub(ellipsis.len_utf8());
    let mut out = String::new();
    let mut used_width = 0usize;
    for grapheme in clean.graphemes(true) {
        let gw = width(grapheme);
        if used_width + gw > max_width || out.len() + grapheme.len() > max_bytes {
            break;
        }
        out.push_str(grapheme);
        used_width += gw;
    }
    out.push(ellipsis);
    out
}

#[cfg(test)]
mod tests {
    use super::super::{
        MAX_TABLE_CELL_BYTES, Rich, RichLimits, from_html, from_html_checked, wrap,
    };
    use super::{
        COMMON_BARE_IDN_TLDS, COMMON_BARE_TLDS, MAX_HINT_BYTES, MAX_HINT_WIDTH, PARSE_TOKEN_BYTES,
    };
    use crate::text::width;

    fn line_texts(rich: &Rich) -> Vec<String> {
        rich.lines
            .iter()
            .map(|line| {
                line.segments
                    .iter()
                    .map(|segment| segment.text.as_str())
                    .collect()
            })
            .collect()
    }

    fn wrapped_text(html: &str, max: usize) -> Vec<String> {
        wrap(&from_html(html), max)
            .into_iter()
            .map(|row| {
                let body: String = row
                    .segments
                    .iter()
                    .map(|segment| segment.text.as_str())
                    .collect();
                format!("{}{body}", row.prefix)
            })
            .collect()
    }

    #[test]
    fn common_bare_tlds_table_is_strictly_sorted() {
        assert!(
            COMMON_BARE_TLDS.windows(2).all(|pair| pair[0] < pair[1]),
            "COMMON_BARE_TLDS must stay strictly sorted for binary_search"
        );
        assert!(
            COMMON_BARE_IDN_TLDS
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "COMMON_BARE_IDN_TLDS must stay strictly sorted for binary_search"
        );
    }

    #[test]
    fn mismatched_url_and_host_text_show_real_destination() {
        // Explicit URL naming another host.
        let rich = from_html(r#"<a href="https://example.org/login">https://bank.example</a>"#);
        assert_eq!(line_texts(&rich), ["https://bank.example (example.org)"]);
        let segs = &rich.lines[0].segments;
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].format.link, Some(0));
        assert_eq!(segs[1].text, " (example.org)");
        assert!(segs[1].format.muted);
        assert_eq!(segs[1].format.link, None);
        assert!(
            wrapped_text(
                r#"<a href="https://example.org/login">https://bank.example</a>"#,
                80
            )[0]
            .contains("example.org")
        );

        // Bare domain naming another host.
        assert_eq!(
            line_texts(&from_html(r#"<a href="https://example.org">bank.com</a>"#)),
            ["bank.com (example.org)"]
        );
        // Domain inside a sentence.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://example.org">Open https://bank.example now</a>"#
            )),
            ["Open https://bank.example now (example.org)"]
        );
        // Subdomain differences (other than single leading `www.`) are shown.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bob.github.io/page">alice.github.io</a>"#
            )),
            ["alice.github.io (bob.github.io)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.example.evil.org">bank.example</a>"#
            )),
            ["bank.example (bank.example.evil.org)"]
        );
        // Trailing space inside link text does not double the space before the note.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://example.org">bank.com </a>next"#
            )),
            ["bank.com (example.org) next"]
        );
    }

    #[test]
    fn scheme_downgrade_ports_userinfo_and_idn_mismatches_are_shown() {
        // https -> http downgrade includes the real scheme.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="http://example.org/path">https://example.org/path</a>"#
            )),
            ["https://example.org/path (http://example.org)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="http://other.example">https://bank.example</a>"#
            )),
            ["https://bank.example (http://other.example)"]
        );
        // Non-default port differences.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://example.org:8443">https://example.org</a>"#
            )),
            ["https://example.org (example.org:8443)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://example.org">https://example.org:8443</a>"#
            )),
            ["https://example.org:8443 (example.org:443)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="http://example.org">example.org:443</a>"#
            )),
            ["example.org:443 (http://example.org:80)"]
        );
        // Userinfo in href or link text always reveals the real host.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.example@other.example/login">https://bank.example</a>"#
            )),
            ["https://bank.example (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.example@other.example/login">open</a>"#
            )),
            ["open (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">https://bank.example@other.example</a>"#
            )),
            ["https://bank.example@other.example (other.example)"]
        );
        // Punycode / Cyrillic lookalike host differs from ASCII link text.
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://p\u{0430}ypal.example\">https://paypal.example</a>"
            )),
            ["https://paypal.example (xn--pypal-4ve.example)"]
        );
        // Zero-width characters inside the text do not hide an address.
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">https\u{200b}://bank\u{200b}.com</a>"
            )),
            ["https\u{200b}://bank\u{200b}.com (other.example)"]
        );
        // Look-alike dots, colons, slashes, and glued punctuation/words are still inspected.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">URL:https://bank.example</a>"#
            )),
            ["URL:https://bank.example (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">bank\u{2024}com</a>"
            )),
            ["bank\u{2024}com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">bank\u{fe52}com</a>"
            )),
            ["bank\u{fe52}com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">https://bank\u{2024}com</a>"
            )),
            ["https://bank\u{2024}com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">https\u{ff1a}//bank.com</a>"
            )),
            ["https\u{ff1a}//bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">https:\u{2215}\u{2215}bank.com</a>"
            )),
            ["https:\u{2215}\u{2215}bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">https:\u{2044}\u{2044}bank.com</a>"
            )),
            ["https:\u{2044}\u{2044}bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">Login:bank.com</a>"#
            )),
            ["Login:bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">Login|bank.com</a>"#
            )),
            ["Login|bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">bank.com,other.example</a>"#
            )),
            ["bank.com,other.example (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">note;bank.com</a>"#
            )),
            ["note;bank.com (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">Site:bank.com:8443/login</a>"#
            )),
            ["Site:bank.com:8443/login (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.com/login">Site:bank.com:8443/login</a>"#
            )),
            ["Site:bank.com:8443/login (bank.com:443)"]
        );
        // Matching glued label, fraction slash in prose, or Matrix ID stays unannotated.
        assert_eq!(
            line_texts(&from_html(
                "<a href=\"https://other.example\">1\u{2044}2 off</a>"
            )),
            ["1\u{2044}2 off"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.com/login">Login:bank.com</a>"#
            )),
            ["Login:bank.com"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://matrix.to/#/@alice:example.org">DM:@alice:example.org</a>"#
            )),
            ["DM:@alice:example.org"]
        );
        // Bare domain with slash or port catches non-default TLDs and IPs too.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">docs.rs/tokio</a>"#
            )),
            ["docs.rs/tokio (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">www.bank.rs</a>"#
            )),
            ["www.bank.rs (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">192.0.2.1:8080</a>"#
            )),
            ["192.0.2.1:8080 (other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">([2001:db8::1]:8443).</a>"#
            )),
            ["([2001:db8::1]:8443). (other.example)"]
        );
        // Very long destination labels stay bounded in display width and bytes.
        let long_host = format!("{}.example", "a".repeat(80));
        let long_rich = from_html(&format!(
            r#"<a href="https://{long_host}">https://bank.example</a>"#
        ));
        let note = long_rich.lines[0].segments.last().expect("note");
        assert!(note.text.starts_with(" (") && note.text.ends_with("…)"));
        assert!(width(&note.text) <= MAX_HINT_WIDTH + 3);
        assert!(note.text.len() <= MAX_HINT_BYTES + 3);
    }

    #[test]
    fn non_http_schemes_and_cross_scheme_mismatches_are_shown() {
        // Different email recipient.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="mailto:bob@other.example">alice@example.org</a>"#
            )),
            ["alice@example.org (mailto:bob@other.example)"]
        );
        // Hidden extra recipient in mailto query.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="mailto:alice@example.org?cc=bob@other.example">alice@example.org</a>"#
            )),
            ["alice@example.org (mailto:alice@example.org?cc=bob@other.example)"]
        );
        // Cross-scheme: email text pointing to a website, or web text pointing to mailto.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">alice@example.org</a>"#
            )),
            ["alice@example.org (https://other.example)"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="mailto:bob@other.example">https://example.org</a>"#
            )),
            ["https://example.org (mailto:bob@other.example)"]
        );
        // Explicit non-HTTP scheme text pointing to an HTTP destination.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">ftp://files.bank.example</a>"#
            )),
            ["ftp://files.bank.example (https://other.example)"]
        );
        // Different matrix: target.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="matrix:u/bob:other.example">matrix:u/alice:example.org</a>"#
            )),
            ["matrix:u/alice:example.org (matrix:u/bob:other.example)"]
        );
        // Different geo: coordinates.
        assert_eq!(
            line_texts(&from_html(r#"<a href="geo:0,0">geo:48.8566,2.3522</a>"#)),
            ["geo:48.8566,2.3522 (geo:0,0)"]
        );
        // Malformed href still triggers an annotation instead of silently matching.
        assert_eq!(
            line_texts(&from_html(r#"<a href="https://">https://bank.example</a>"#)),
            ["https://bank.example (https://)"]
        );
    }

    #[test]
    fn matching_links_mentions_and_filenames_are_not_annotated() {
        let unchanged = [
            // Plain descriptive words.
            (
                r#"<a href="https://example.org/docs">read the docs</a>"#,
                "read the docs",
            ),
            // Exact URL or same host with another path.
            (
                r#"<a href="https://example.org/a/b">https://example.org/x</a>"#,
                "https://example.org/x",
            ),
            // http -> https upgrade.
            (
                r#"<a href="https://example.org">http://example.org</a>"#,
                "http://example.org",
            ),
            // Single leading `www.` equivalence in either direction.
            (
                r#"<a href="https://www.example.org/login">example.org</a>"#,
                "example.org",
            ),
            (
                r#"<a href="https://example.org/login">www.example.org</a>"#,
                "www.example.org",
            ),
            // Same IDN in Unicode vs punycode.
            (
                r#"<a href="https://xn--bcher-kva.example">https://bücher.example</a>"#,
                "https://bücher.example",
            ),
            (
                r#"<a href="https://bücher.example">https://bücher.example</a>"#,
                "https://bücher.example",
            ),
            // Default port matches omitted port (and schemeless :443 matches https).
            (
                r#"<a href="https://example.org:443/x">https://example.org</a>"#,
                "https://example.org",
            ),
            (
                r#"<a href="https://example.org/x">example.org:443</a>"#,
                "example.org:443",
            ),
            // Matching bracketed IPv6 literal.
            (
                r#"<a href="https://[2001:db8::1]:8443/app">[2001:db8::1]:8443</a>"#,
                "[2001:db8::1]:8443",
            ),
            // Matching mailto (subject query allowed).
            (
                r#"<a href="mailto:alice@example.org?subject=Hi">alice@example.org</a>"#,
                "alice@example.org",
            ),
            // Matching matrix: and geo: with extra parameters.
            (
                r#"<a href="matrix:r/rust:example.org?via=example.org">matrix:r/rust:example.org</a>"#,
                "matrix:r/rust:example.org",
            ),
            (
                r#"<a href="geo:48.8566,2.3522;u=10">geo:48.8566,2.3522</a>"#,
                "geo:48.8566,2.3522",
            ),
            // Matrix mentions, room aliases, room IDs, and Fediverse handles.
            (
                r#"<a href="https://matrix.to/#/@alice:example.org">@alice:example.org</a>"#,
                "@alice:example.org",
            ),
            (
                r#"<a href="https://matrix.to/#/%23rust:example.org">#rust:example.org</a>"#,
                "#rust:example.org",
            ),
            (
                r#"<a href="https://matrix.to/#/!room:example.org">!room:example.org</a>"#,
                "!room:example.org",
            ),
            (
                r#"<a href="https://mastodon.example/@alice">@alice@mastodon.example</a>"#,
                "@alice@mastodon.example",
            ),
            // Code/document filenames, paths, versions, package pins, abbreviations, identifiers.
            (
                r#"<a href="https://git.example.org/repo/rich.rs">rich.rs</a>"#,
                "rich.rs",
            ),
            (
                r#"<a href="https://git.example.org/repo/rich.rs#L10">rich.rs#L10</a>"#,
                "rich.rs#L10",
            ),
            (
                r#"<a href="https://git.example.org/repo/README.md">README.md</a>"#,
                "README.md",
            ),
            (
                r#"<a href="https://git.example.org/repo/README.md#top">README.md#top</a>"#,
                "README.md#top",
            ),
            (
                r#"<a href="https://git.example.org/repo/check.sh">check.sh</a>"#,
                "check.sh",
            ),
            (
                r#"<a href="https://git.example.org/repo/test.py">test.py</a>"#,
                "test.py",
            ),
            (
                r#"<a href="https://git.example.org/repo/Cargo.toml">Cargo.toml</a>"#,
                "Cargo.toml",
            ),
            (
                r#"<a href="https://git.example.org/repo/default.nix">default.nix</a>"#,
                "default.nix",
            ),
            (
                r#"<a href="https://git.example.org/repo/engine/src/rich.rs">engine/src/rich.rs</a>"#,
                "engine/src/rich.rs",
            ),
            (
                r#"<a href="https://example.org/release">v1.9.1</a>"#,
                "v1.9.1",
            ),
            (
                r#"<a href="https://example.org/release">1.9.1</a>"#,
                "1.9.1",
            ),
            (
                r#"<a href="https://example.org/release">1.9.0.1</a>"#,
                "1.9.0.1",
            ),
            (
                r#"<a href="https://crates.io/crates/serde">serde@1.0.210</a>"#,
                "serde@1.0.210",
            ),
            (
                r#"<a href="https://spec.matrix.org">event.id</a>"#,
                "event.id",
            ),
            (r#"<a href="https://example.org">e.g.</a>"#, "e.g."),
            (r#"<a href="https://example.org">foo.bar</a>"#, "foo.bar"),
            // Archive URL pointing to same host with embedded second URL in path.
            (
                r#"<a href="https://web.archive.org/web/2026/https://bank.example">https://web.archive.org/web/2026/https://bank.example</a>"#,
                "https://web.archive.org/web/2026/https://bank.example",
            ),
        ];
        for (html, expected) in unchanged {
            assert_eq!(line_texts(&from_html(html)), [expected], "html: {html}");
        }
    }

    #[test]
    fn split_tags_unclosed_links_spoilers_tables_and_caps_work() {
        // Formatted pieces inside one link are inspected together.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example"><b>https://</b><i>bank.example</i></a>"#
            )),
            ["https://bank.example (other.example)"]
        );
        // Multi-line link places the note on the line holding the first mismatching address.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">https://bank.example<br>click here</a>"#
            )),
            ["https://bank.example (other.example)", "click here"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">https://bank.com<br><br><br><br><br><br>x</a>"#
            )),
            ["https://bank.com (other.example)", "", "", "", "", "", "x"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example"><p>https://bank.com</p><p>more</p><p>end</p></a>"#
            )),
            ["https://bank.com (other.example)", "", "more", "", "end"]
        );
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">click here<br>https://bank.example<br>end</a>"#
            )),
            ["click here", "https://bank.example (other.example)", "end"]
        );
        // Multi-line link with embedded userinfo and plain prose annotates its first line.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://bank.example@other.example/login">open<br>more<br>end</a>"#
            )),
            ["open (other.example)", "more", "end"]
        );
        // Unclosed <a> still gets annotated at the end of the message.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://other.example">https://bank.example"#
            )),
            ["https://bank.example (other.example)"]
        );
        // Multiple mismatched links on the same line keep their order.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://one.example">a.com</a> and <a href="https://two.example">b.com</a>"#
            )),
            ["a.com (one.example) and b.com (two.example)"]
        );
        // Nested <a> tags do not merge outer fragments across the inner link.
        assert_eq!(
            line_texts(&from_html(
                r#"<a href="https://one.example">see <a href="https://two.example">https://bank.example</a> now</a>"#
            )),
            ["see https://bank.example (two.example) now"]
        );
        // Spoilered link keeps the appended note inside the spoiler.
        let spoiler = from_html(
            r#"<span data-mx-spoiler><a href="https://other.example">https://bank.example</a></span>"#,
        );
        let note = spoiler.lines[0].segments.last().expect("annotation");
        assert_eq!(note.text, " (other.example)");
        assert!(note.format.spoiler);
        assert!(note.format.muted);
        assert_eq!(note.format.link, None);

        // Link inside a table cell is annotated on the line holding the address and stays
        // within MAX_TABLE_CELL_BYTES.
        let table = from_html(
            r#"<table><tr><td><a href="https://other.example">https://bank.example<br>click here</a></td></tr></table>"#,
        );
        let cell_lines: Vec<String> = table.tables[0].rows[0].cells[0]
            .lines
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect())
            .collect();
        assert_eq!(
            cell_lines,
            ["https://bank.example (other.example)", "click here"]
        );

        let huge_path = "a".repeat(MAX_TABLE_CELL_BYTES);
        let full_table = from_html(&format!(
            r#"<table><tr><td><a href="https://other.example">https://bank.example/{huge_path}</a></td></tr></table>"#
        ));
        let full_cell = &full_table.tables[0].rows[0].cells[0];
        let full_bytes: usize = full_cell.lines.iter().flatten().map(|s| s.text.len()).sum();
        assert!(full_bytes <= MAX_TABLE_CELL_BYTES + '…'.len_utf8());
        let full_text: String = full_cell
            .lines
            .iter()
            .flatten()
            .map(|s| s.text.as_str())
            .collect();
        assert!(full_text.contains("(other.example)"));

        // Cell packed with non-link text before a tiny mismatched link never exceeds the
        // byte cap and never leaves an un-annotated clickable mismatched link.
        let filler = "x".repeat(MAX_TABLE_CELL_BYTES - 9);
        let packed_table = from_html(&format!(
            r#"<table><tr><td>{filler} <a href="https://other.example">bank.com</a></td></tr></table>"#
        ));
        let packed_cell = &packed_table.tables[0].rows[0].cells[0];
        let packed_bytes: usize = packed_cell
            .lines
            .iter()
            .flatten()
            .map(|s| s.text.len())
            .sum();
        assert!(packed_bytes <= MAX_TABLE_CELL_BYTES + '…'.len_utf8());
        assert!(
            packed_cell
                .lines
                .iter()
                .flatten()
                .all(|s| s.format.link.is_none()),
            "when the note cannot fit the cell byte cap, the link is disarmed"
        );

        // Segment cap accounts for appended annotations.
        let tight = RichLimits {
            max_segments: 1,
            ..RichLimits::DEFAULT
        };
        assert_eq!(
            from_html_checked(
                r#"<a href="https://other.example">https://bank.example</a>"#,
                tight
            ),
            None
        );
        assert_eq!(
            line_texts(&Rich::of_with_limits(
                Some(r#"<a href="https://other.example">https://bank.example</a>"#),
                "plain fallback",
                tight
            )),
            ["plain fallback"]
        );
    }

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

    #[test]
    fn non_ascii_prose_stays_quiet_while_idn_and_lookalike_tlds_are_annotated() {
        // Ordinary text in Russian, Greek, Chinese, Japanese, and German is not annotated.
        for prose in [
            "и т.д.",
            "т.е. здесь",
            "Привет.Как дела",
            "что.то",
            "π.χ. εδώ",
            "点击这里。谢谢",
            "詳しくはこちら。ご覧ください",
            "Hallo.Über",
        ] {
            let html = format!(r#"<a href="https://other.example">{prose}</a>"#);
            assert_eq!(line_texts(&from_html(&html)), [prose], "prose: {prose}");
        }

        // Real IDN TLDs, mixed-script TLDs, look-alike bare TLDs, and explicit schemes/paths
        // in other scripts still get annotated.
        for addr in [
            "президент.рф",
            "例子.中国",
            "bank.\u{0441}om",
            "bank.\u{0441}\u{043e}\u{043c}",
            "https://что.то",
            "что.то/login",
            "что.то:8080",
        ] {
            let html = format!(r#"<a href="https://other.example">{addr}</a>"#);
            assert_eq!(
                line_texts(&from_html(&html)),
                [format!("{addr} (other.example)")],
                "addr: {addr}"
            );
        }
    }
}
