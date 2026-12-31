//! Where a link leads ([`LinkTarget`]), whether that is what its text says, and what the note
//! behind it says if not. The same host with and without `www.` counts as the same, and so does
//! `https` where the text says `http`. The other way round does not.

use unicode_segmentation::UnicodeSegmentation;
use url::Url;

use super::address::parse_email_address;
use super::claimed::Claimed;
use crate::text::{sanitize_line, width};

/// Maximum display width and UTF-8 byte length of an inline destination note.
pub(super) const MAX_HINT_WIDTH: usize = 64;
pub(super) const MAX_HINT_BYTES: usize = 256;

pub(super) enum LinkTarget {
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

impl LinkTarget {
    pub(super) fn parse(href: &str) -> Self {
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
    pub(super) fn always_annotate(&self) -> bool {
        matches!(
            self,
            Self::Http {
                has_userinfo: true,
                ..
            }
        )
    }

    pub(super) fn matches(&self, claimed: &Claimed) -> bool {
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

    pub(super) fn mismatch_label(&self, claimed: Option<&Claimed>) -> String {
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

fn hosts_match(a: &str, b: &str) -> bool {
    strip_single_www(a) == strip_single_www(b)
}

fn strip_single_www(host: &str) -> &str {
    host.strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(host)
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
