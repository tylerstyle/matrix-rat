//! Reading what somebody types or pastes to say which room, message or person they mean: an address
//! (`#room:server`), an id, a `matrix.to` or `matrix:` link. What cannot be meant is refused with a
//! sentence for the user.
//!
//! Such text comes from others as well, in links. It is never sliced: `manage.rs` says why.

use matrix_sdk::ruma::matrix_uri::MatrixId;
use matrix_sdk::ruma::{EventId, MatrixToUri, MatrixUri, RoomAliasId, RoomId, ServerName, UserId};

/// What a typed or pasted address points at.
#[derive(Clone, PartialEq, Eq)]
pub enum Address {
    Room {
        /// `#alias:server` or `!id:server`.
        target: String,
        /// Servers that know the room, for joining by id.
        via: Vec<String>,
    },
    /// A message inside a room (`!id:server` or `#alias:server`, `$event`).
    Event {
        room: String,
        event: String,
        via: Vec<String>,
    },
    User(String),
}

/// Hand-written: who or what someone wants to reach stays out of logs.
impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Room { via, .. } => write!(f, "Address::Room(via {} servers)", via.len()),
            Self::Event { via, .. } => write!(f, "Address::Event(via {} servers)", via.len()),
            Self::User(_) => f.write_str("Address::User"),
        }
    }
}

/// Formats a room address (`#alias:server` or `!id:server`) and `via` servers as
/// accepted by the Join input.
const NOT_AN_ADDRESS: &str =
    "That is not a room address. Use #room:server, !id:server or a matrix.to link.";
const NOT_A_USER: &str = "A user ID looks like @name:server.";
const NOT_A_SERVER: &str = "What follows the address is not a server name.";
const BAD_MATRIX_TO: &str = "That matrix.to link could not be read.";
const BAD_MATRIX_URI: &str = "That matrix: link could not be read.";
/// The longest address or link that is looked at.
const INPUT_MAX: usize = 2048;
/// What the Matrix specification allows for an identifier, in bytes.
const ID_MAX: usize = 255;
/// More servers than this only make the request longer.
pub const VIA_MAX: usize = 5;

/// Characters with no place in an identifier: whitespace, everything `text::sanitize`
/// would take out, and the invisible ones that make two different ids look the same.
fn bad_id_char(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
        )
}

fn clean_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ID_MAX && !id.chars().any(bad_id_char)
}

/// What can go into a one-line input: `text` without control characters and
/// direction overrides, on one line.
pub fn clean_input(text: &str) -> String {
    crate::text::sanitize_line(text)
}

/// A room id or alias as the server wants it, or nothing. Checked after links were
/// decoded, so nothing can hide behind percent signs.
fn checked_room(id: &str) -> Option<String> {
    if !clean_id(id) {
        return None;
    }
    // By the sigil, not by slicing off a byte: an id from someone else's state event may
    // start with a letter of more than one byte.
    if let Some(body) = id.strip_prefix('#') {
        let (local, server) = body.split_once(':')?;
        (!local.is_empty() && !server.is_empty()).then_some(())?;
        return RoomAliasId::parse(id).ok().map(|alias| alias.to_string());
    }
    let body = id.strip_prefix('!')?;
    if body.contains(['#', '?', '/', '!', '@', '$']) {
        return None;
    }
    // Newer rooms have ids without a server part; where there is one, both parts count.
    if let Some((opaque, server)) = body.split_once(':') {
        (!opaque.is_empty() && ServerName::parse(server).is_ok()).then_some(())?;
    } else if body.is_empty() {
        return None;
    }
    RoomId::parse(id).ok().map(|id| id.to_string())
}

/// A room id (never an alias) as the server wants it, or nothing: for ids that come
/// from someone else's state events (a tombstone, a room's creation).
pub(crate) fn checked_room_id(id: &str) -> Option<String> {
    checked_room(id).filter(|id| id.starts_with('!'))
}

/// The server a user id names, if it is a valid one.
pub(crate) fn server_of_user(user_id: &str) -> Option<String> {
    let user = checked_user(user_id)?;
    let (_, server) = user.split_once(':')?;
    ServerName::parse(server).ok().map(|name| name.to_string())
}

/// The server part of a room id, for the rooms whose ids still have one.
pub(crate) fn server_of_room(room_id: &str) -> Option<String> {
    let room = checked_room_id(room_id)?;
    let (_, server) = room.split_once(':')?;
    ServerName::parse(server).ok().map(|name| name.to_string())
}

fn checked_event(id: &str) -> Option<String> {
    if !clean_id(id) || !id.starts_with('$') {
        return None;
    }
    EventId::parse(id).ok().map(|event| event.to_string())
}

fn checked_user(id: &str) -> Option<String> {
    if !clean_id(id) {
        return None;
    }
    let (local, server) = id.strip_prefix('@')?.split_once(':')?;
    (!local.is_empty() && !server.is_empty()).then_some(())?;
    UserId::parse(id).ok().map(|user| user.to_string())
}

/// Adds a server to ask, once, up to `VIA_MAX`.
fn push_via(via: &mut Vec<String>, name: &str) -> Result<(), String> {
    if !clean_id(name) {
        return Err(NOT_A_SERVER.to_owned());
    }
    let server = ServerName::parse(name).map_err(|_| NOT_A_SERVER.to_owned())?;
    let server = server.to_string();
    if via.len() < VIA_MAX && !via.contains(&server) {
        via.push(server);
    }
    Ok(())
}

/// What follows `https://matrix.to/#/` if `link` is such a link (in any spelling of
/// the scheme and host); `Some("")` for a matrix.to link of another shape.
fn matrix_to_rest(link: &str) -> Option<&str> {
    for base in ["https://matrix.to/#/", "http://matrix.to/#/"] {
        if let Some(head) = link.get(..base.len())
            && head.eq_ignore_ascii_case(base)
        {
            return link.get(base.len()..);
        }
    }
    let lower = link.to_ascii_lowercase();
    (lower.starts_with("https://matrix.to") || lower.starts_with("http://matrix.to")).then_some("")
}

/// True if `url` is a Matrix link (`matrix:` or `matrix.to/#`) that should be handled in-app
/// rather than opened in an external browser.
pub fn is_matrix_link(url: &str) -> bool {
    let trimmed = url.trim();
    let trimmed = trimmed.strip_prefix('<').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('>').unwrap_or(trimmed).trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("matrix:")
        || lower.starts_with("https://matrix.to/#")
        || lower.starts_with("http://matrix.to/#")
}

/// Checks the identifier parts of a link's path: as many as allowed, none empty. The
/// library that reads the links looks at the first byte of each part without checking
/// that there is one. Returns the path without slashes around it.
fn path_parts<'a>(path: &'a str, allowed: &[usize]) -> Option<&'a str> {
    let path = path.trim_matches('/');
    let mut count = 0;
    for part in path.split('/') {
        if part.is_empty() {
            return None;
        }
        count += 1;
    }
    allowed.contains(&count).then_some(path)
}

/// Understands `#alias:server`, `!id:server` (optionally followed by `?via=server` or
/// by server names), `@user:server`, and `matrix.to` / `matrix:` links pasted as they
/// are. The error is a sentence for the user.
pub fn parse_address(input: &str) -> Result<Address, String> {
    let input = input.trim();
    let input = input.strip_prefix('<').unwrap_or(input);
    let input = input.strip_suffix('>').unwrap_or(input).trim();
    if input.is_empty() {
        return Err("Enter an address first.".to_owned());
    }
    if input.len() > INPUT_MAX {
        return Err("That is too long to be an address.".to_owned());
    }
    // The address itself, then perhaps the names of servers to ask.
    let mut words = input.split_whitespace();
    let first = words.next().unwrap_or_default().trim_end_matches(',');
    let mut via: Vec<String> = Vec::new();
    for word in words.flat_map(|word| word.split(',')) {
        if !word.is_empty() {
            push_via(&mut via, word.strip_prefix("via=").unwrap_or(word))?;
        }
    }
    if first.chars().any(bad_id_char) {
        return Err(NOT_AN_ADDRESS.to_owned());
    }

    let (id, link_via) = if let Some(rest) = matrix_to_rest(first) {
        let (path, query) = match rest.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (rest, None),
        };
        let path = path_parts(path, &[1, 2]).ok_or_else(|| BAD_MATRIX_TO.to_owned())?;
        let mut link = format!("https://matrix.to/#/{path}");
        if let Some(query) = query {
            link.push('?');
            link.push_str(query);
        }
        let link = MatrixToUri::parse(&link).map_err(|_| BAD_MATRIX_TO.to_owned())?;
        (link.id().clone(), link.via().to_vec())
    } else if let Some(rest) = first
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("matrix:"))
        .and_then(|_| first.get(7..))
    {
        // No server belongs in front of the path, and nothing behind the query.
        if rest.starts_with("//") || rest.contains('#') {
            return Err(BAD_MATRIX_URI.to_owned());
        }
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let path = path_parts(path, &[2, 4]).ok_or_else(|| BAD_MATRIX_URI.to_owned())?;
        let link = MatrixUri::parse(&format!("matrix:{path}?{query}"))
            .map_err(|_| BAD_MATRIX_URI.to_owned())?;
        (link.id().clone(), link.via().to_vec())
    } else if first.starts_with('@') {
        return checked_user(first)
            .map(Address::User)
            .ok_or_else(|| NOT_A_USER.to_owned());
    } else if first.starts_with('#') {
        let target = checked_room(first).ok_or_else(|| NOT_AN_ADDRESS.to_owned())?;
        return Ok(Address::Room { target, via });
    } else if first.starts_with('!') {
        let (id, query) = first.split_once('?').unwrap_or((first, ""));
        let target = checked_room(id).ok_or_else(|| NOT_AN_ADDRESS.to_owned())?;
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            if let Some(name) = pair.strip_prefix("via=") {
                push_via(&mut via, name)?;
            }
        }
        return Ok(Address::Room { target, via });
    } else {
        return Err(NOT_AN_ADDRESS.to_owned());
    };

    // From a link: what it decodes to has to pass the same checks as what is typed.
    let (room, event) = match &id {
        MatrixId::Room(id) => (id.to_string(), None),
        MatrixId::RoomAlias(alias) => (alias.to_string(), None),
        MatrixId::Event(room, event) => (room.to_string(), Some(event.to_string())),
        MatrixId::User(user) => {
            return checked_user(user.as_str())
                .map(Address::User)
                .ok_or_else(|| NOT_A_USER.to_owned());
        }
        _ => return Err(NOT_AN_ADDRESS.to_owned()),
    };
    let target = checked_room(&room).ok_or_else(|| NOT_AN_ADDRESS.to_owned())?;
    for server in link_via {
        push_via(&mut via, server.as_str())?;
    }
    if let Some(event) = event {
        let event = checked_event(&event).ok_or_else(|| NOT_AN_ADDRESS.to_owned())?;
        return Ok(Address::Event {
            room: target,
            event,
            via,
        });
    }
    Ok(Address::Room { target, via })
}

/// A complete user id, from what was typed (`@name:server`, `name:server`, or a link
/// to a user).
pub fn parse_user(input: &str) -> Result<String, String> {
    let input = input.trim();
    let input = input.strip_prefix('<').unwrap_or(input);
    let input = input.strip_suffix('>').unwrap_or(input).trim();
    if input.is_empty() {
        return Err("Enter a user ID first.".to_owned());
    }
    if input.len() > INPUT_MAX {
        return Err(NOT_A_USER.to_owned());
    }
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("matrix:")
    {
        return match parse_address(input) {
            Ok(Address::User(user)) => Ok(user),
            _ => Err(NOT_A_USER.to_owned()),
        };
    }
    if input.starts_with(['#', '!', '$', '+']) {
        return Err(NOT_A_USER.to_owned());
    }
    let with_sigil = if input.starts_with('@') {
        input.to_owned()
    } else {
        format!("@{input}")
    };
    checked_user(&with_sigil).ok_or_else(|| NOT_A_USER.to_owned())
}

/// The part of a new room's address before the colon, from what was typed.
pub fn parse_alias_local(input: &str) -> Result<String, String> {
    let input = input.trim();
    let local = input.strip_prefix('#').unwrap_or(input);
    if local.is_empty() {
        return Err("A public room needs an address.".to_owned());
    }
    if local.contains(':') {
        return Err("Only the part before the colon; your server adds its own name.".to_owned());
    }
    if local.chars().any(char::is_whitespace) {
        return Err("An address cannot contain spaces.".to_owned());
    }
    // The same rules the complete address has to pass. The server's name is not
    // known here; the server has the last word on the length.
    if local.contains('#') || checked_room(&format!("#{local}:example.org")).is_none() {
        return Err("That address is not valid.".to_owned());
    }
    Ok(local.to_owned())
}

#[cfg(test)]
mod tests;
