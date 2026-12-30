//! What the login screen is given over a reload of the page: the homeserver used last, and a note
//! of why the user is there. A note is kept as a code, never as text.

use crate::matrix::auth::kv::Kv;
use crate::matrix::auth::{LOGGED_OUT_EXPIRED, LOGGED_OUT_UNTOLD};

/// The last homeserver URL that logged in successfully, kept in `localStorage` across
/// logouts so the login form prefills it instead of falling back to `matrix.org`. Stores
/// only the homeserver URL (never user, device, or tokens).
pub(crate) const LAST_HOMESERVER: &str = "mr.homeserver";

/// What the next start of this tab says on the login screen, in `sessionStorage`: a code
/// of [`NOTES`], never text (the page reloads after a logout).
pub(crate) const NOTE: &str = "mr.note";

/// Maximum character length remembered in [`LAST_HOMESERVER`].
const MAX_HOMESERVER_CHARS: usize = 256;

/// Whether `value` is a clean, bounded homeserver input (either a bare server name like
/// `matrix.org` / `localhost:6167` or an `http`/`https` URL without userinfo, query,
/// fragment, whitespace, or control/format characters), matching what the login form accepts.
fn valid_homeserver(value: &str) -> bool {
    if value.is_empty() || value.chars().count() > MAX_HOMESERVER_CHARS {
        return false;
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if crate::text::sanitize_line(value) != value {
        return false;
    }
    if value.contains("://") {
        url::Url::parse(value).ok().is_some_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.has_host()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
        })
    } else {
        if value.contains(['/', '?', '#', '@']) {
            return false;
        }
        url::Url::parse(&format!("https://{value}"))
            .ok()
            .is_some_and(|parsed| {
                parsed.has_host()
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
                    && parsed.path() == "/"
                    && parsed.query().is_none()
                    && parsed.fragment().is_none()
            })
    }
}

/// Remembers what the user typed in the Homeserver field after a successful login
/// (trimmed, control characters removed, one trailing `/` stripped from bare names,
/// <= 256 chars; only the homeserver address, never the username, device, or tokens).
pub(crate) fn remember_homeserver(kv: &dyn Kv, homeserver: &str) {
    let cleaned: String = homeserver
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let cleaned = cleaned.trim();
    let cleaned = if cleaned.contains("://") {
        cleaned
    } else {
        cleaned.strip_suffix('/').unwrap_or(cleaned)
    };
    if valid_homeserver(cleaned) {
        let _ = kv.set(LAST_HOMESERVER, cleaned);
    }
}

/// Reads the last homeserver address remembered after a successful login, refusing any
/// empty, overlong, malformed, or control-character-bearing value.
pub(crate) fn last_homeserver(kv: &dyn Kv) -> Option<String> {
    kv.get(LAST_HOMESERVER).filter(|raw| valid_homeserver(raw))
}

/// The notes a start may say after the page reloaded itself, by their codes in
/// [`NOTE`]: only these texts go over, never other text.
const NOTES: [(&str, &str); 2] = [
    ("logged-out-untold", LOGGED_OUT_UNTOLD),
    ("logged-out-expired", LOGGED_OUT_EXPIRED),
];

/// The code under which `note` is kept for the next start, if it is one of [`NOTES`].
pub(crate) fn note_code(note: &str) -> Option<&'static str> {
    NOTES
        .into_iter()
        .find(|(_, text)| *text == note)
        .map(|(code, _)| code)
}

/// The note a code kept for the next start stands for; nothing for any other value.
pub(crate) fn note_text(code: &str) -> Option<&'static str> {
    NOTES
        .into_iter()
        .find(|(known, _)| *known == code)
        .map(|(_, text)| text)
}

/// Stores `note` in `sessionStorage` under [`NOTE`] as a closed enum code when it is one
/// of [`NOTES`]; any other text is ignored.
pub(crate) fn keep_note_in(session: &dyn Kv, note: &str) {
    if let Some(code) = note_code(note) {
        let _ = session.set(NOTE, code);
    }
}

/// Consumes and removes [`NOTE`] from `sessionStorage` once, translating only known codes
/// so a reload or bfcache restore never replays a stale or arbitrary note.
pub(crate) fn take_note_from(session: &dyn Kv) -> Option<&'static str> {
    let code = session.get(NOTE)?;
    session.remove(NOTE);
    note_text(&code)
}

#[cfg(test)]
mod tests;
