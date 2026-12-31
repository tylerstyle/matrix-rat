//! An address that is written without a scheme: a host ([`parse_bare_host`]), or a mail address
//! ([`parse_email_address`], which reads the one behind a `mailto:` as well). `rich.rs`, `1.9.0.1`
//! and `foo.bar` look much like a host and are seldom one. So a name counts only with a port, a
//! slash or `www.`, or with an ending that is known (`tld.rs`), and four numbers only with a port
//! or a slash. An IPv6 address in brackets counts as it is.

use url::{Host, Url};

use super::claimed::Claimed;
use super::tld::{is_recognized_bare_tld, is_valid_tld};

pub(super) fn parse_bare_host(tok: &str) -> Option<Claimed> {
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

pub(super) fn parse_email_address(addr: &str) -> Option<String> {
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
