//! Room management on the UI side: the addresses people type or paste, and the state of
//! the two popups ("New chat or room" and "Room info").

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

use std::collections::HashMap;

use matrix_sdk::ruma::matrix_uri::MatrixId;
use matrix_sdk::ruma::{EventId, MatrixToUri, MatrixUri, RoomAliasId, RoomId, ServerName, UserId};

use crate::lineedit::{EditOutcome, LineEdit};
use crate::lists::{Move, Place};
use crate::matrix::{
    AllowLock, Doubt, MemberRole, NotifyLevel, PermissionsEdit, RoomAllow, RoomDetails,
    RoomGuestAccess, RoomImagePackInfo, RoomJoinRule, RoomKnockRequest, RoomMember,
    RoomPermissions, SpaceChild,
};
use crate::model::{RoomKind, disambiguated};
use crate::person::{self, Own, Person, PersonStep};
use crate::rowguard::RowGuard;
use crate::scroll::Drawn;
use crate::time::Instant;
use crate::verify::GUARD;

// ----- addresses ---------------------------------------------------------------------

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
/// The longest text any of the one-line inputs of the room popups takes.
pub const FIELD_MAX: usize = 1024;
/// The longest message that can be begun while its chat is being made: no server takes an
/// event of more bytes.
pub const MESSAGE_MAX: usize = 64 * 1024;
/// What servers accept for a room name: its input stops there.
pub const NAME_MAX: usize = 255;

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

// ----- "New chat or room" ------------------------------------------------------------

/// The server whose public rooms Browse shows when the own server lists none for the
/// search: the biggest list there is.
pub const DIR_FALLBACK: &str = "matrix.org";

/// What an address in Browse's search field names.
#[derive(Clone, PartialEq, Eq)]
pub enum BrowseTarget {
    /// A room: its address or id, and the servers to ask about it.
    Room { target: String, via: Vec<String> },
    /// A person: their profile, where a chat with them starts.
    Person(String),
}

/// Hand-written, as for [`Address`]: the room or person stays out of logs.
impl std::fmt::Debug for BrowseTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Room { via, .. } => write!(f, "BrowseTarget::Room(via {} servers)", via.len()),
            Self::Person(_) => f.write_str("BrowseTarget::Person"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Pick one of the ways below.
    Choose,
    Direct,
    Create,
    /// A space: a room that gathers other rooms.
    CreateSpace,
    /// Join a room: search the public room directory, or name a room (or a person) by
    /// its address or a link.
    Browse,
    /// Inspect an unjoined room's summary before joining or asking to join.
    Preview,
    /// Invite someone to the room the popup was opened for.
    Invite,
}

impl Stage {
    pub const CHOICES: [Stage; 4] = [
        Stage::Browse,
        Stage::Direct,
        Stage::Create,
        Stage::CreateSpace,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Stage::Choose => "New chat or room",
            Stage::Direct => "Start a direct chat",
            Stage::Create => "Create a room",
            Stage::CreateSpace => "Create a space",
            Stage::Browse => "Join a room",
            Stage::Preview => "Room preview",
            Stage::Invite => "Invite to this room",
        }
    }

    /// What the chooser says under the title.
    pub fn summary(self) -> &'static str {
        match self {
            Stage::Direct => "With one person, by user ID",
            Stage::Create => "Private or public, with a name of your choice",
            Stage::CreateSpace => "A place that gathers rooms, to share or to tidy up",
            Stage::Browse => "Search by name, or paste an address or a link",
            Stage::Choose | Stage::Preview | Stage::Invite => "",
        }
    }
}

/// Said when an invitation is sent off before it is known what it would share.
pub const PAST_NOT_YET: &str =
    "Still checking what they can read of the past. Try again in a moment.";

/// What someone invited can read of what was written before; `share`: whether they are to
/// be sent the keys, where that is the user's to say.
fn past_note(past: crate::matrix::PastMessages, share: bool) -> &'static str {
    use crate::matrix::PastMessages;
    match past {
        PastMessages::Shareable if share => "They can read what was written before they came.",
        PastMessages::Shareable => "They can read only what is written from now on.",
        PastMessages::Open => {
            "They can read what was written before they came: this room is not encrypted."
        }
        PastMessages::FromInvite => {
            "This room shows them only what is written after the invitation."
        }
        PastMessages::FromJoin => "This room shows them only what is written after they join.",
        PastMessages::NoCrossSigning => {
            "They can read only what is written from now on: sharing past messages takes \
             cross-signing keys, which your account does not have yet."
        }
        PastMessages::Unverified => {
            "They can read only what is written from now on: to share past messages, verify \
             this device first."
        }
        PastMessages::Unknown => {
            "What they can read of the past could not be found out. No keys to past messages \
             are sent."
        }
    }
}

/// What the user is told of an invitation that went out: `accepted` a request to join, or
/// sent of their own accord.
pub fn invited_text(accepted: bool, past: crate::matrix::PastShared) -> &'static str {
    use crate::matrix::PastShared;
    match (accepted, past) {
        (false, PastShared::Given) => "Invited · past messages shared",
        (false, PastShared::NoVerifiedDevice) => {
            "Invited · no past messages: they have no verified device"
        }
        (false, PastShared::Unsure) => "Invited · past shared if they have a verified device",
        (false, PastShared::Changed) => {
            "Invitation sent · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        }
        (false, PastShared::No) => "Invitation sent",
        (true, PastShared::Given) => "Accepted · past messages shared",
        (true, PastShared::NoVerifiedDevice) => {
            "Accepted · no past messages: they have no verified device"
        }
        (true, PastShared::Unsure) => "Accepted · past shared if they have a verified device",
        (true, PastShared::Changed) => {
            "Join request accepted · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        }
        (true, PastShared::No) => "Join request accepted",
    }
}

/// What the user is told when they are out of the room `name`, if that is still known, in
/// which they `was`: only who was in a room has left it.
pub fn left_text(was: crate::matrix::PreviewMembership, name: Option<&str>) -> String {
    use crate::matrix::PreviewMembership;
    let name = name.filter(|name| !crate::text::is_blank(name));
    match (was, name) {
        (PreviewMembership::Invited, Some(name)) => format!("Declined {name}"),
        (PreviewMembership::Invited, None) => "Invitation declined".to_owned(),
        (PreviewMembership::Knocked, Some(name)) => format!("Join request withdrawn: {name}"),
        (PreviewMembership::Knocked, None) => "Join request withdrawn".to_owned(),
        (
            PreviewMembership::Joined | PreviewMembership::Banned | PreviewMembership::None,
            Some(name),
        ) => format!("Left {name}"),
        (PreviewMembership::Joined | PreviewMembership::Banned | PreviewMembership::None, None) => {
            "Left the room".to_owned()
        }
    }
}

/// What the user is told when an invitation or accepted join request went out without
/// past messages: `not_shared` when the room stopped allowing sharing while the popup was
/// open, otherwise because the switch had gone off by itself and stayed off.
pub fn invited_without_text(accepted: bool, not_shared: bool) -> &'static str {
    match (accepted, not_shared) {
        (false, true) => "Invited · past messages not shared",
        (false, false) => "Invited · no past messages",
        (true, true) => "Accepted · past messages not shared",
        (true, false) => "Accepted · no past messages",
    }
}

/// Said above the requests to join a room whose past newcomers can read.
pub const ACCEPTED_READ_PAST: &str = "Whoever you accept can read what was written before.";

/// What is known of the person in the field of an invitation, before they are sent the keys
/// to past messages.
#[derive(Clone)]
pub struct PersonCheck {
    /// Whom this is about.
    user_id: String,
    /// Number of the question, until it is answered.
    request: Option<u64>,
    /// What there is to say about them; it turned the switch off.
    doubt: Option<Doubt>,
    /// What the switch said before that, which holds for everybody else.
    share_usual: bool,
    /// When this was said: the switch and the button take nothing for a moment
    /// ([`crate::verify::GUARD`]), so that a key meant for the switch as it was does not
    /// turn it on again.
    since: Instant,
    /// What there is to say was on screen when the popup was drawn last.
    on_screen: bool,
}

/// Action button inside the Room Preview screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewButton {
    Open,
    Accept,
    Withdraw,
    Join,
    Knock,
    Cancel,
}

impl PreviewButton {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open room",
            Self::Accept => "Accept invite",
            Self::Withdraw => "Withdraw request",
            Self::Join => "Join room",
            Self::Knock => "Ask to join",
            Self::Cancel => "Cancel",
        }
    }
}

/// Something in the room popups that can be clicked. Keys do the same through these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Show this stage of the "new" popup, opening it if need be.
    Stage(Stage),
    /// Put the cursor into this slot of the form.
    Slot(usize),
    /// Flip the switch in this slot of the form.
    Flip(usize),
    /// The form's button.
    Submit,
    /// A row of the room info view: select it and do what it does.
    Row(usize),
    /// A row of the room info view: change its value by this step.
    Step(usize, i8),
    /// Select a row of the room info view without doing anything.
    Select(usize),
    /// Direct chat with the selected member.
    MemberChat,
    /// Remove the selected member from the room (asks first).
    MemberRemove,
    /// Open the ban prompt for the selected member.
    MemberBan,
    /// Unban the selected banned member (asks first).
    MemberUnban,
    /// Open the role chooser for the selected member.
    MemberRole,
    /// Pick an option inside the open role chooser.
    RoleOption(usize),
    /// Ignore or stop ignoring the selected member (asks first).
    MemberIgnore,
    /// Accept the selected incoming knock request.
    KnockAccept,
    /// Decline the selected incoming knock request (asks first).
    KnockDecline,
    /// Open the ban prompt for the selected incoming knock request.
    KnockBan,
    /// Favourite on or off for the room in question, without a popup.
    Favourite,
    /// Low priority on or off for the room in question, without a popup.
    LowPriority,
    /// Pick a room directory search result.
    BrowseRow(usize),
    /// Show the room whose address is in Browse's search field.
    BrowseAddress,
    /// Click a button in the room preview screen.
    PreviewBtn(usize),
    /// Open the room info for the open room, whatever has the focus (its name was clicked).
    OpenInfo,
    /// Pick an option inside a setting choice subview (JoinRule or History).
    SettingChoice(usize),
    /// Focus or activate a slot/button inside a Room Settings subview.
    SettingSlot(usize),
    /// Highlight an address entry inside the Addresses subview.
    AddressRow(usize),
    /// Promote an address entry to main canonical alias.
    AddressMakeMain(usize),
    /// Publish a local-only address as an alternate address.
    AddressPublishAlt(usize),
    /// Unpublish a canonical or alternate address.
    AddressUnpublish(usize),
    /// Delete a local address on our own homeserver.
    AddressDeleteLocal(usize),
    /// Set a permission threshold `(action_index, power_level)`.
    PermSet(usize, i64),
    /// Pick a space to put the room in question into.
    AddToSpace,
    /// Take the room in question out of the space the room list is narrowed to
    /// (shown in its room info, which asks first).
    RemoveFromSpace,
    /// Pick a room to put into the space the room list is narrowed to.
    AddRoomToSpace,
    /// Open the selected room of a space, or preview it if we are not in it.
    ChildOpen,
    /// Suggested on or off for the selected room of a space.
    ChildSuggest,
    /// Take the selected room out of the space (asks first).
    ChildRemove,
}

/// The form behind Ctrl-N. One popup for all stages, so going back keeps what was typed.
#[derive(Clone)]
pub struct NewPopup {
    pub stage: Stage,
    /// Cursor in the chooser.
    pub choice: usize,
    /// Opened at a form directly: Esc closes instead of going back to the chooser.
    pub single: bool,
    pub user: LineEdit,
    /// The first message to that person, typed while the chat is being made
    /// ([`Self::takes_message`]): it goes along into the chat's message box, unsent.
    pub message: LineEdit,
    pub name: LineEdit,
    pub topic: LineEdit,
    pub public: bool,
    pub alias: LineEdit,
    pub encrypted: bool,
    /// The slot with the cursor (see `Self::slots`).
    pub focus: usize,
    /// What is being waited for; input is locked meanwhile.
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    /// Id and name of the room to invite to.
    pub room: Option<(String, String)>,
    /// Who asked to join it, where the user accepted that and something has to be decided
    /// first: inviting this person accepts them ([`Self::accepts`]).
    pub join_request: Option<String>,
    /// That room is a space.
    pub into_space: bool,
    /// What someone invited to that room can read of its past, once the worker has said;
    /// never asked of a space, which has no messages.
    pub past: Option<crate::matrix::PastMessages>,
    /// Number of the first request for [`Self::past`]. The popup's room never changes, so
    /// the answer to any request from this one on is good; those of a popup closed before
    /// have lower numbers.
    pub past_request: Option<u64>,
    /// When it was asked for last.
    pub past_asked: Option<Instant>,
    /// Send the keys to past messages along. On, as the room's own setting says, until the
    /// user turns it off, or there is something to say about the person first
    /// ([`Self::doubt`]): then it takes the user to turn it on again.
    pub share_past: bool,
    /// What is known of the person in the field, once the worker was asked.
    pub check: Option<PersonCheck>,
    /// Number of the request whose answer is awaited; answers to others are not ours.
    pub request: Option<u64>,
    /// The chat is there (its room id, and since when), and the room list does not have it
    /// yet: what is typed still goes here ([`Self::busy`] stays), until this very chat opens,
    /// whatever other room opens meanwhile.
    pub made: Option<(String, Instant)>,
    /// Type-ahead user search matches shown under the user ID field.
    pub user_results: Vec<crate::matrix::UserMatch>,
    /// The server has more people who match than it gave: said below them.
    pub user_more: bool,
    /// Highlighted row inside `user_results`, if the user stepped into the dropdown.
    pub user_selected: Option<usize>,
    /// The first of `user_results` that is shown.
    pub user_scroll: usize,
    /// How many of them the last draw had room for: none where it did not show them.
    pub user_page: usize,
    /// The highlighted row that a draw has brought into view already: the wheel may take it
    /// out of view since.
    pub user_in_view: Option<usize>,
    /// True while a debounced/worker user directory lookup is pending for this input.
    pub user_searching: bool,
    /// Generation of the most recent user search started from this popup.
    pub user_search_gen: Option<u64>,
    /// Public room directory search filter.
    pub dir_query: LineEdit,
    /// Optional server name for public room directory (`None` / blank = own homeserver).
    pub dir_server: LineEdit,
    /// Placeholder label for the own homeserver in the directory server field.
    pub dir_default_server: Option<String>,
    /// Public rooms returned so far for the active directory search.
    pub dir_results: Vec<crate::matrix::PublicRoom>,
    /// Where the user is in `dir_results`.
    pub dir_place: Place,
    /// Whether another page of directory results exists on the server.
    pub dir_has_more: bool,
    /// True while an initial directory search is pending.
    pub dir_searching: bool,
    /// True while a pagination batch is pending.
    pub dir_loading_more: bool,
    /// Generation of the active directory search.
    pub dir_search_gen: Option<u64>,
    /// Directory lookup error shown cleanly instead of hanging.
    pub dir_error: Option<String>,
    /// The server whose list is shown because the own server's had nothing for the
    /// search ([`DIR_FALLBACK`]); `None` while the list is the one asked for.
    pub dir_fallback: Option<String>,
    /// Room ID or alias for the room preview screen.
    pub preview_target: String,
    /// Homeservers passed via `via=` for previewing/joining/knocking.
    pub preview_via: Vec<String>,
    /// True while `ManageCmd::Preview` is in flight.
    pub preview_loading: bool,
    /// Request number matching the pending `ManageEvent::Preview`.
    pub preview_request: Option<u64>,
    /// Fetched (or directory-seeded) preview summary.
    pub preview: Option<crate::matrix::RoomPreview>,
    /// Optional knock reason entered on the preview screen.
    pub preview_reason: LineEdit,
    /// True when the preview was opened from `Browse` so Cancel/Esc returns there.
    pub preview_from_browse: bool,
}

/// Hand-written: what is typed here (names, topics, who is being written to) is private.
impl std::fmt::Debug for NewPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewPopup")
            .field("stage", &self.stage)
            .field("busy", &self.busy)
            .field("made", &self.made.is_some())
            .finish_non_exhaustive()
    }
}

impl NewPopup {
    pub const NAME: usize = 0;
    pub const TOPIC: usize = 1;
    pub const ACCESS: usize = 2;
    /// The address of a public room, or the encryption switch of a private one.
    pub const EXTRA: usize = 3;
    pub const BUTTON: usize = 4;
    /// The message to somebody the chat is being made with. No slot to step to: it is there
    /// while nothing else is.
    pub const MESSAGE: usize = 5;

    /// The switch for past messages of an invitation, under the field for the person.
    pub const SHARE: usize = 1;

    pub const DIR_SEARCH: usize = 0;
    pub const DIR_SERVER: usize = 1;

    pub fn new(stage: Stage) -> Self {
        Self {
            stage,
            choice: 0,
            single: stage != Stage::Choose,
            user: LineEdit::new().with_max_bytes(FIELD_MAX),
            message: LineEdit::message().with_max_bytes(MESSAGE_MAX),
            name: LineEdit::new().with_max_bytes(NAME_MAX),
            topic: LineEdit::new().with_max_bytes(FIELD_MAX),
            public: false,
            alias: LineEdit::new().with_max_bytes(FIELD_MAX),
            encrypted: true,
            focus: 0,
            busy: None,
            error: None,
            room: None,
            join_request: None,
            into_space: false,
            past: None,
            past_request: None,
            past_asked: None,
            share_past: true,
            check: None,
            request: None,
            made: None,
            user_results: Vec::new(),
            user_more: false,
            user_selected: None,
            user_scroll: 0,
            user_page: 0,
            user_in_view: None,
            user_searching: false,
            user_search_gen: None,
            dir_query: LineEdit::new().with_max_bytes(FIELD_MAX),
            dir_server: LineEdit::new().with_max_bytes(FIELD_MAX),
            dir_default_server: None,
            dir_results: Vec::new(),
            dir_place: Place::default(),
            dir_has_more: false,
            dir_searching: false,
            dir_loading_more: false,
            dir_search_gen: None,
            dir_error: None,
            dir_fallback: None,
            preview_target: String::new(),
            preview_via: Vec::new(),
            preview_loading: false,
            preview_request: None,
            preview: None,
            preview_reason: LineEdit::new().with_max_bytes(FIELD_MAX),
            preview_from_browse: false,
        }
    }

    pub fn slots(&self) -> usize {
        match self.stage {
            Stage::Choose => Stage::CHOICES.len(),
            Stage::Create | Stage::CreateSpace => Self::BUTTON + 1,
            Stage::Browse => 2,
            Stage::Preview => usize::from(self.preview_has_reason()) + self.preview_buttons().len(),
            Stage::Direct => 1,
            Stage::Invite => 1 + usize::from(self.share_offered()),
        }
    }

    /// The chat with the person in the field is being made: meanwhile the first message to
    /// them can be typed.
    pub fn takes_message(&self) -> bool {
        self.stage == Stage::Direct && self.busy.is_some()
    }

    /// There is a message in it that would be lost with the window, whether it is being typed
    /// or waits for the next try.
    pub fn message_written(&self) -> bool {
        !crate::text::is_blank(&self.message)
    }

    /// Nothing is waited for any more, and nothing came of it: the form is as it was before,
    /// and what was typed meanwhile stays for the next try (blanks are nothing to keep).
    pub fn stop_waiting(&mut self) {
        self.busy = None;
        self.request = None;
        self.made = None;
        if !self.message_written() {
            self.message.clear();
        }
    }

    /// The text being typed into, if the cursor is in a text field.
    pub fn field_mut(&mut self) -> Option<&mut LineEdit> {
        self.field_at_mut(self.focus)
    }

    pub fn field_at_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        match (self.stage, slot) {
            (Stage::Direct | Stage::Invite, 0) => Some(&mut self.user),
            (Stage::Direct, Self::MESSAGE) if self.takes_message() => Some(&mut self.message),
            (Stage::Browse, Self::DIR_SEARCH) => Some(&mut self.dir_query),
            (Stage::Browse, Self::DIR_SERVER) => Some(&mut self.dir_server),
            (Stage::Preview, 0) if self.preview_has_reason() => Some(&mut self.preview_reason),
            (Stage::Create | Stage::CreateSpace, Self::NAME) => Some(&mut self.name),
            (Stage::Create | Stage::CreateSpace, Self::TOPIC) => Some(&mut self.topic),
            (Stage::Create | Stage::CreateSpace, Self::EXTRA) if self.public => {
                Some(&mut self.alias)
            }
            _ => None,
        }
    }

    /// [`Self::field_at_mut`], to read.
    pub fn field_at(&self, slot: usize) -> Option<&LineEdit> {
        match (self.stage, slot) {
            (Stage::Direct | Stage::Invite, 0) => Some(&self.user),
            (Stage::Direct, Self::MESSAGE) if self.takes_message() => Some(&self.message),
            (Stage::Browse, Self::DIR_SEARCH) => Some(&self.dir_query),
            (Stage::Browse, Self::DIR_SERVER) => Some(&self.dir_server),
            (Stage::Preview, 0) if self.preview_has_reason() => Some(&self.preview_reason),
            (Stage::Create | Stage::CreateSpace, Self::NAME) => Some(&self.name),
            (Stage::Create | Stage::CreateSpace, Self::TOPIC) => Some(&self.topic),
            (Stage::Create | Stage::CreateSpace, Self::EXTRA) if self.public => Some(&self.alias),
            _ => None,
        }
    }

    /// Flips the switch in `slot`; false if there is none.
    pub fn flip(&mut self, slot: usize) -> bool {
        match (self.stage, slot) {
            (Stage::Create | Stage::CreateSpace, Self::ACCESS) => self.public = !self.public,
            (Stage::Create, Self::EXTRA) if !self.public => self.encrypted = !self.encrypted,
            (Stage::Invite, Self::SHARE) if self.share_offered() => {
                if self.just_doubted() {
                    return true;
                }
                // Only somebody who can read why it is off has been told.
                if self.share_past || self.doubt_on_screen() {
                    self.share_past = !self.share_past;
                }
                // What failed was failing to share: not the news any more. What there is to
                // say about the person stays, whichever way the switch is.
                self.error = self.doubt().map(|doubt| doubt.reason().to_owned());
            }
            _ => return false,
        }
        true
    }

    /// Whether the user has a say in sharing past messages with the person invited.
    pub fn share_offered(&self) -> bool {
        self.past_shareable() && !matches!(self.doubt(), Some(Doubt::NoLongerVerified))
    }

    /// Inviting the person in the field accepts their request to join. (The field can be
    /// changed: then it is an invitation as any other.)
    pub fn accepts(&self) -> bool {
        let asked = self.join_request.as_ref();
        self.stage == Stage::Invite
            && asked.is_some_and(|user_id| parse_user(self.user.as_str()).as_ref() == Ok(user_id))
    }

    /// The person goes without past messages because the switch went off by itself, or is not
    /// there: not because the user turned it off.
    pub fn holds_past_back(&self) -> bool {
        self.doubt().is_some() && !(self.share_offered() && self.share_past)
    }

    /// Whether the room's past could go along with this invitation.
    fn past_shareable(&self) -> bool {
        self.stage == Stage::Invite && self.past == Some(crate::matrix::PastMessages::Shareable)
    }

    /// What there is to say about the person in the field before the past is shared with them.
    pub fn doubt(&self) -> Option<&Doubt> {
        self.check.as_ref()?.doubt.as_ref()
    }

    /// What there is to say about the person is what the popup says now.
    pub fn says_doubt(&self) -> bool {
        self.busy.is_none()
            && self.doubt().is_some_and(|doubt| {
                let said = self.error.as_deref();
                said.is_some_and(|said| said.contains(doubt.headline()))
            })
    }

    /// Something was said about the person only a moment ago.
    pub fn just_doubted(&self) -> bool {
        self.check
            .as_ref()
            .is_some_and(|check| check.doubt.is_some() && check.since.elapsed() < GUARD)
    }

    /// Nothing there is to say about the person is missing on the screen.
    fn doubt_on_screen(&self) -> bool {
        self.check
            .as_ref()
            .is_none_or(|check| check.doubt.is_none() || check.on_screen)
    }

    /// The popup was drawn with these `lines` of its message in view.
    pub fn message_drawn(&mut self, lines: &[String]) {
        if let Some(check) = &mut self.check
            && let Some(doubt) = &check.doubt
        {
            check.on_screen = lines.join(" ").contains(doubt.headline());
        }
    }

    /// The guard time is over.
    #[cfg(test)]
    pub fn settle(&mut self) {
        if let Some(check) = &mut self.check
            && let Some(before) = check.since.checked_sub(GUARD)
        {
            check.since = before;
        }
    }

    /// The person in the field, if the past could go to them and nobody asked yet how they
    /// stand.
    pub fn person_to_check(&self) -> Option<String> {
        if !self.past_shareable() || self.busy.is_some() {
            return None;
        }
        let user_id = parse_user(self.user.as_str()).ok()?;
        (!self.is_checked(&user_id)).then_some(user_id)
    }

    fn is_checked(&self, user_id: &str) -> bool {
        self.check
            .as_ref()
            .is_some_and(|check| check.user_id == user_id)
    }

    /// The worker was asked about `user_id`, with this number.
    pub fn check_asked(&mut self, user_id: String, request: u64) {
        self.forget_person();
        self.check = Some(PersonCheck {
            user_id,
            request: Some(request),
            doubt: None,
            share_usual: self.share_past,
            since: Instant::now(),
            on_screen: false,
        });
    }

    /// The worker's answer to the question `request`. One about somebody who is no longer in
    /// the field is dropped, and so is one that comes when the invitation is on its way: the
    /// worker has looked again for that.
    pub fn answer_check(&mut self, request: u64, doubt: Option<Doubt>) {
        if self.busy.is_some() {
            return;
        }
        let Some(check) = &mut self.check else {
            return;
        };
        if check.request != Some(request) {
            return;
        }
        check.request = None;
        if let Some(doubt) = doubt {
            let user_id = check.user_id.clone();
            self.error = Some(doubt.reason().to_owned());
            self.set_doubt(user_id, doubt);
        }
    }

    /// There is something to say about `user_id`, the person in the field: the past is not
    /// shared with them unless the user turns it on now.
    pub fn set_doubt(&mut self, user_id: String, doubt: Doubt) {
        self.forget_person();
        self.check = Some(PersonCheck {
            user_id,
            request: None,
            doubt: Some(doubt),
            share_usual: self.share_past,
            since: Instant::now(),
            on_screen: false,
        });
        self.share_past = false;
        self.focus = self.focus.min(self.slots() - 1);
    }

    /// The field was typed into. What was said of one person says nothing of the next.
    pub fn person_edited(&mut self) {
        match parse_user(self.user.as_str()) {
            // A space more, or the like: what was said still holds.
            Ok(user_id) if self.is_checked(&user_id) => {
                if let Some(doubt) = self.doubt() {
                    self.error = Some(doubt.reason().to_owned());
                }
            }
            _ => self.forget_person(),
        }
    }

    fn forget_person(&mut self) {
        if let Some(check) = self.check.take()
            && check.doubt.is_some()
        {
            self.share_past = check.share_usual;
        }
    }

    /// What the person invited will be able to read of the past, in a line for the popup.
    pub fn past_note(&self) -> Option<&'static str> {
        if self.stage != Stage::Invite {
            return None;
        }
        match self.past {
            Some(past) => Some(past_note(past, self.share_past)),
            None => self
                .past_request
                .map(|_| "Checking what they can read of the past…"),
        }
    }

    /// The worker's answer to `request`. The first one counts: what the popup says does not
    /// change under a user who has read it.
    pub fn answer_past(&mut self, request: u64, past: crate::matrix::PastMessages) {
        if self.past.is_some() || self.past_request.is_none_or(|first| request < first) {
            return;
        }
        self.past = Some(past);
        // "Still checking" is over.
        if self.busy.is_none() && self.error.as_deref() == Some(PAST_NOT_YET) {
            self.error = None;
        }
        self.focus = self.focus.min(self.slots() - 1);
    }

    /// Whether the slot can take the cursor: a private space has nothing to say in
    /// the slot where a room has its encryption switch (spaces are not encrypted).
    pub fn live(&self, slot: usize) -> bool {
        !(self.stage == Stage::CreateSpace && slot == Self::EXTRA && !self.public)
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots() as isize;
        if self.stage == Stage::Choose {
            self.choice = (self.choice as isize + delta).rem_euclid(count) as usize;
        } else {
            self.focus = (self.focus as isize + delta).rem_euclid(count) as usize;
            if !self.live(self.focus) {
                let past = if delta < 0 { -1 } else { 1 };
                self.focus = (self.focus as isize + past).rem_euclid(count) as usize;
            }
        }
    }

    pub fn go(&mut self, stage: Stage) {
        self.stage = stage;
        self.focus = 0;
        self.error = None;
        // Its reason went with the error.
        self.forget_person();
        self.clear_user_search();
        if stage != Stage::Preview {
            self.preview_loading = false;
            self.preview_request = None;
            self.preview_from_browse = false;
        }
    }

    pub fn clear_user_search(&mut self) {
        self.user_results.clear();
        self.user_more = false;
        self.user_selected = None;
        self.user_in_view = None;
        self.user_scroll = 0;
        self.user_searching = false;
        self.user_search_gen = None;
    }

    /// The window is drawn without the people found. Once it shows them again, the highlighted
    /// one is among those.
    pub fn no_people_shown(&mut self) {
        self.user_page = 0;
        self.user_in_view = None;
    }

    /// A key moves through the people found. Above the first of them nobody is highlighted: Enter
    /// is for what is in the field then.
    pub fn go_user_search(&mut self, to: Move) {
        let Some(last) = self.user_results.len().checked_sub(1) else {
            self.user_selected = None;
            return;
        };
        self.user_selected = match (self.user_selected, to) {
            (None, Move::Up) => Some(last),
            (None | Some(0), Move::Up | Move::PageUp) => None,
            // From above the first one.
            (at, _) => {
                let at = at.map_or(-1, |at| at as isize);
                let to = at.saturating_add(to.rows(self.user_page));
                Some(to.clamp(0, last as isize) as usize)
            }
        };
        self.user_in_view = None;
    }

    /// Takes the people who are `gone` out of those found. The highlight stays with its
    /// person, not with their row, and goes with them: Enter never means somebody else than
    /// before. Who is in view stays there too.
    pub fn drop_people_found(&mut self, gone: impl Fn(&str) -> bool) {
        let people = &self.user_results;
        let left_above = |row: usize| {
            let above = people.iter().take(row);
            above.filter(|person| !gone(&person.user_id)).count()
        };
        let row_now = |row: usize| {
            let person = people.get(row)?;
            (!gone(&person.user_id)).then(|| left_above(row))
        };
        self.user_selected = self.user_selected.and_then(row_now);
        self.user_in_view = self.user_in_view.and_then(row_now);
        self.user_scroll = left_above(self.user_scroll);
        self.user_results.retain(|person| !gone(&person.user_id));
    }

    /// The wheel and a swipe go through the people found, down with `lines` above 0. What is
    /// highlighted and what is in the field stay as they are, as in Browse.
    pub fn scroll_user_search(&mut self, lines: isize) {
        if self.user_page > 0 {
            let last = self.user_results.len().saturating_sub(self.user_page);
            self.user_scroll = self.user_scroll.saturating_add_signed(lines).min(last);
        }
    }

    /// The search field holds an address or a link instead of words to search for: a
    /// room's (or a message's, for its room) or a person's. A directory search for it finds
    /// the room only if that server happens to list it, so Browse offers it itself instead.
    pub fn dir_address(&self) -> Option<BrowseTarget> {
        Some(match parse_address(self.dir_query.as_str()).ok()? {
            Address::Room { target, via }
            | Address::Event {
                room: target, via, ..
            } => BrowseTarget::Room { target, via },
            Address::User(user_id) => BrowseTarget::Person(user_id),
        })
    }

    /// The words to ask [`DIR_FALLBACK`]'s list for, when the own server's list just came
    /// back empty for them: only once per search, and not when that server is ours or
    /// another server was asked for by name.
    pub fn dir_fallback_query(&self) -> Option<String> {
        let ours = self.dir_default_server.as_deref().unwrap_or_default();
        (self.stage == Stage::Browse
            && self.busy.is_none()
            && self.dir_fallback.is_none()
            && self.dir_results.is_empty()
            && clean_input(self.dir_server.as_str()).trim().is_empty()
            && !ours.eq_ignore_ascii_case(DIR_FALLBACK))
        .then(|| clean_input(self.dir_query.as_str()).trim().to_owned())
    }

    pub fn clear_dir_search(&mut self) {
        self.dir_results.clear();
        self.dir_place.restart();
        self.dir_has_more = false;
        self.dir_searching = false;
        self.dir_loading_more = false;
        self.dir_search_gen = None;
        self.dir_error = None;
        self.dir_fallback = None;
    }

    /// The highlighted room, or with `by_view` the last one on the screen, is near the end of
    /// what is there, and the server has more.
    pub fn near_dir_end(&self, by_view: bool) -> bool {
        let len = self.dir_results.len();
        let place = &self.dir_place;
        let at = if by_view {
            place.scroll + place.page.max(1)
        } else {
            place.selected
        };
        self.dir_has_more
            && !self.dir_searching
            && !self.dir_loading_more
            && (by_view || len > 0)
            && at + 3 >= len
    }

    pub fn preview_buttons(&self) -> Vec<PreviewButton> {
        use crate::matrix::PreviewMembership;
        if let Some(preview) = &self.preview {
            match preview.membership {
                PreviewMembership::Joined => {
                    return vec![PreviewButton::Open, PreviewButton::Cancel];
                }
                PreviewMembership::Invited => {
                    return vec![PreviewButton::Accept, PreviewButton::Cancel];
                }
                PreviewMembership::Knocked => {
                    return vec![PreviewButton::Withdraw, PreviewButton::Cancel];
                }
                PreviewMembership::Banned => return vec![PreviewButton::Cancel],
                PreviewMembership::None => {}
            }
            let mut out = Vec::new();
            if preview.join_rule.can_join() {
                out.push(PreviewButton::Join);
            }
            if preview.join_rule.can_knock() {
                out.push(PreviewButton::Knock);
            }
            out.push(PreviewButton::Cancel);
            out
        } else if self.preview_loading {
            vec![PreviewButton::Cancel]
        } else {
            // Preview failed or offline: still let the user attempt a join/knock or cancel.
            vec![
                PreviewButton::Join,
                PreviewButton::Knock,
                PreviewButton::Cancel,
            ]
        }
    }

    pub fn preview_has_reason(&self) -> bool {
        self.preview_buttons().contains(&PreviewButton::Knock)
    }

    pub fn preview_button_at(&self, slot: usize) -> Option<PreviewButton> {
        let base = usize::from(self.preview_has_reason());
        slot.checked_sub(base)
            .and_then(|i| self.preview_buttons().get(i).copied())
    }

    pub fn default_preview_focus(&self) -> usize {
        if let Some(pos) = self
            .preview_buttons()
            .iter()
            .position(|b| *b != PreviewButton::Cancel)
        {
            usize::from(self.preview_has_reason()) + pos
        } else {
            usize::from(self.preview_has_reason())
        }
    }
}

// ----- "Room info" -------------------------------------------------------------------

/// Admin-editable or inspectable room settings inside the collapsible Room settings section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomSetting {
    JoinRule,
    GuestAccess,
    /// Listed in the public directory of the user's homeserver.
    Directory,
    History,
    Encryption,
    Picture,
    Addresses,
    Direct,
    Permissions,
    /// Replace the room with a new one of the server's current room version.
    Upgrade,
}

impl RoomSetting {
    pub const ALL: [Self; 10] = [
        Self::JoinRule,
        Self::GuestAccess,
        Self::Directory,
        Self::History,
        Self::Encryption,
        Self::Picture,
        Self::Addresses,
        Self::Direct,
        Self::Permissions,
        Self::Upgrade,
    ];
}

/// Why a room that is bridged cannot be upgraded from here: a bridge may follow the new
/// room or may not, and there is no way to find out short of trying on a real chat.
pub const BRIDGED_NO_UPGRADE: &str = "A bridged room can't be upgraded here.";
/// Why a room cannot be upgraded by someone whose power level does not allow it.
pub const NO_UPGRADE_RIGHTS: &str = "You do not have permission to upgrade this room.";
/// Why a room that was upgraded (or closed) already cannot be upgraded again.
pub const UPGRADED_ALREADY: &str = "This room has been replaced already.";
/// Why who may upgrade is not known yet: the room's permissions (or its creation, which
/// names its creators) have not arrived, as just after joining it.
pub const PERMISSIONS_NOT_YET: &str =
    "This room's permissions have not arrived yet. Try again in a moment.";

/// Said when a join rule that lets the members of a space in would name none.
pub const NO_SPACE_CHOSEN: &str = "Choose at least one space.";
/// What stands for a space the user is not in: its id says nothing to a person, and its
/// name is not known here.
pub const UNKNOWN_SPACE: &str = "a space you are not in";

/// A space in the list of those whose members may join.
#[derive(Clone, PartialEq, Eq)]
pub struct SpaceChoice {
    pub id: String,
    /// Safe to show; `None` for a space the user is not in.
    pub name: Option<String>,
    /// Ticked.
    pub on: bool,
    /// In the room's own list, as far as it is known here.
    pub was: bool,
}

/// Which spaces it is about stays out of logs.
impl std::fmt::Debug for SpaceChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpaceChoice(on: {}, was: {})", self.on, self.was)
    }
}

/// The spaces to choose from: those the room lets in already, then the others the user is
/// in (`joined`, id and name, in the order of the room list).
pub fn space_choices(
    allow: &RoomAllow,
    joined: impl IntoIterator<Item = (String, String)>,
) -> Vec<SpaceChoice> {
    let mut rows: Vec<SpaceChoice> = allow
        .spaces
        .iter()
        .map(|space| SpaceChoice {
            id: space.id.clone(),
            name: space.name.clone(),
            on: true,
            was: true,
        })
        .collect();
    for (id, name) in joined {
        match rows.iter_mut().find(|row| row.id == id) {
            // As the room list calls it.
            Some(row) => row.name = Some(name),
            None => rows.push(SpaceChoice {
                id,
                name: Some(name),
                on: false,
                was: false,
            }),
        }
    }
    rows
}

/// Brings the choices up to date with the room's list, changed by someone else while the
/// user chooses. What the user ticked or unticked stays so, and so does a name as the room
/// list has it; one not known until now is filled in.
fn follow_allow(rows: &mut Vec<SpaceChoice>, allow: &RoomAllow) {
    for row in rows.iter_mut() {
        let theirs = allow.spaces.iter().find(|space| space.id == row.id);
        let is = theirs.is_some();
        if row.on == row.was {
            row.on = is;
        }
        row.was = is;
        if row.name.is_none() {
            row.name = theirs.and_then(|space| space.name.clone());
        }
    }
    for space in &allow.spaces {
        if !rows.iter().any(|row| row.id == space.id) {
            rows.push(SpaceChoice {
                id: space.id.clone(),
                name: space.name.clone(),
                on: true,
                was: true,
            });
        }
    }
}

/// Something only the server knows, asked for when the room settings are opened.
#[derive(Clone)]
pub struct Asked<T> {
    /// The request whose answer is waited for: any other is about another room, or older.
    request: Option<u64>,
    value: Option<Result<T, String>>,
}

impl<T> Default for Asked<T> {
    fn default() -> Self {
        Self {
            request: None,
            value: None,
        }
    }
}

impl<T> Asked<T> {
    /// What is known: `None` while nothing is, or why it could not be read.
    pub fn value(&self) -> Option<&Result<T, String>> {
        self.value.as_ref()
    }

    pub fn known(&self) -> Option<&T> {
        self.value.as_ref()?.as_ref().ok()
    }

    /// Asked for (again). What was known stays until the answer; a failure does not.
    fn ask(&mut self, request: u64) {
        self.request = Some(request);
        if matches!(self.value, Some(Err(_))) {
            self.value = None;
        }
    }

    fn answer(&mut self, request: u64, value: Result<T, String>) {
        if self.request == Some(request) {
            self.request = None;
            self.value = Some(value);
        }
    }

    /// Known without asking: a change of ours went through, or nothing can be asked. An
    /// answer still on its way may be from before.
    pub fn set(&mut self, value: Result<T, String>) {
        self.request = None;
        self.value = Some(value);
    }

    /// The answer will not come any more.
    fn give_up(&mut self) {
        if self.request.take().is_some() && self.value.is_none() {
            self.value = Some(Err("The connection was interrupted.".to_owned()));
        }
    }
}

/// A selectable row of the room info view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InfoRow {
    Favourite,
    LowPriority,
    Pinned,
    /// The room's pictures, videos and files (the gallery).
    Gallery,
    Notify,
    Name,
    Topic,
    Invite,
    OwnName,
    /// Pick a space to put this room into.
    AddToSpace,
    /// Take this room out of the space the room list is narrowed to.
    RemoveFromSpace,
    Leave,
    /// Index into the details' incoming knock request list.
    KnockRequest(usize),
    /// In a space: pick a room to put into it.
    AddChild,
    /// In a space: index into the details' list of its rooms.
    Child(usize),
    /// Index into the details' stable `m.room.image_pack` packs.
    ImagePack(usize),
    /// Collapsible `▸ Room settings` / `▾ Room settings` row right above `Members`.
    SettingsToggle,
    /// One setting row inside the expanded Room settings section.
    Setting(RoomSetting),
    /// Index into the details' member list.
    Member(usize),
}

impl InfoRow {
    /// The label of the row's value while it is being typed (only the name, the own
    /// name and the topic are).
    pub fn edit_label(self) -> &'static str {
        match self {
            InfoRow::Name => "Name",
            InfoRow::OwnName => "Your name",
            InfoRow::Topic
            | InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Invite
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::KnockRequest(_)
            | InfoRow::AddChild
            | InfoRow::Child(_)
            | InfoRow::ImagePack(_)
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_)
            | InfoRow::Member(_) => "Topic",
        }
    }
}

/// What a row of the room info stands for, whatever its number is: the same one as before
/// where the list has changed.
#[derive(PartialEq, Eq, Hash)]
enum RowId<'a> {
    Request(&'a str),
    Child(&'a str),
    ImagePack(&'a str),
    Member(&'a str),
    /// One of those there is only one of.
    Row(InfoRow),
}

impl<'a> RowId<'a> {
    fn all(rows: &InfoRows, details: Option<&'a RoomDetails>) -> Vec<Self> {
        rows.iter().map(|row| Self::of(*row, details)).collect()
    }

    fn of(row: InfoRow, details: Option<&'a RoomDetails>) -> Self {
        let named = match row {
            InfoRow::KnockRequest(index) => details
                .and_then(|details| details.knock_requests.get(index))
                .map(|req| Self::Request(&req.user_id)),
            InfoRow::Child(index) => details
                .and_then(|details| details.space.as_ref()?.children.get(index))
                .map(|child| Self::Child(&child.room_id)),
            InfoRow::ImagePack(index) => details
                .and_then(|details| details.image_packs.get(index))
                .map(|pack| Self::ImagePack(&pack.state_key)),
            InfoRow::Member(index) => details
                .and_then(|details| details.members.get(index))
                .map(|member| Self::Member(&member.user_id)),
            InfoRow::Favourite
            | InfoRow::LowPriority
            | InfoRow::Pinned
            | InfoRow::Gallery
            | InfoRow::Notify
            | InfoRow::Name
            | InfoRow::Topic
            | InfoRow::Invite
            | InfoRow::OwnName
            | InfoRow::AddToSpace
            | InfoRow::RemoveFromSpace
            | InfoRow::Leave
            | InfoRow::AddChild
            | InfoRow::SettingsToggle
            | InfoRow::Setting(_) => None,
        };
        named.unwrap_or(Self::Row(row))
    }
}

/// One combined row in the Room Addresses subview.
#[derive(Clone, PartialEq, Eq)]
pub struct AddressEntry {
    pub alias: String,
    pub is_canonical: bool,
    pub is_alt: bool,
    pub is_local: bool,
}

impl std::fmt::Debug for AddressEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressEntry")
            .field("is_canonical", &self.is_canonical)
            .field("is_alt", &self.is_alt)
            .field("is_local", &self.is_local)
            .finish_non_exhaustive()
    }
}

/// Combines canonical, alternate, and local homeserver aliases into a stable list.
pub fn address_entries(details: &RoomDetails) -> Vec<AddressEntry> {
    let mut entries = Vec::<AddressEntry>::new();
    let push =
        |entries: &mut Vec<AddressEntry>, alias: &str, canonical: bool, alt: bool, local: bool| {
            if let Some(existing) = entries.iter_mut().find(|e| e.alias == alias) {
                existing.is_canonical |= canonical;
                existing.is_alt |= alt;
                existing.is_local |= local;
            } else {
                entries.push(AddressEntry {
                    alias: alias.to_owned(),
                    is_canonical: canonical,
                    is_alt: alt,
                    is_local: local,
                });
            }
        };
    if let Some(main) = &details.canonical_alias {
        push(&mut entries, main, true, false, false);
    }
    for alt in &details.alt_aliases {
        push(&mut entries, alt, false, true, false);
    }
    for local in &details.local_aliases {
        push(&mut entries, local, false, false, true);
    }
    entries
}

/// Validates and expands `#name` or `#name:server` typed in the Addresses subview.
pub fn normalize_alias_input(raw: &str, own_homeserver: Option<&str>) -> Result<String, String> {
    let mut text = crate::text::sanitize_line(raw).trim().to_owned();
    if let Some(inner) = text
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        && !inner.is_empty()
    {
        text = inner.trim().to_owned();
    }
    if text.is_empty() {
        return Err("Enter a room address like #name:server.".to_owned());
    }
    if text.chars().any(char::is_whitespace) {
        return Err("A room address cannot contain spaces.".to_owned());
    }
    if !text.starts_with('#') {
        text.insert(0, '#');
    }
    if !text.contains(':') {
        let Some(hs) = own_homeserver.filter(|s| !s.is_empty()) else {
            return Err("Include the homeserver, like #name:example.org.".to_owned());
        };
        text.push(':');
        text.push_str(hs);
    }
    RoomAliasId::parse(&text)
        .map(|a| a.to_string())
        .map_err(|_| "That is not a valid room address (use #name:server).".to_owned())
}

/// Actions exposed in the Room Permissions subview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermAction {
    SendMessages,
    Invite,
    Kick,
    Ban,
    Redact,
    ChangeSettings,
}

impl PermAction {
    pub const ALL: [Self; 6] = [
        Self::SendMessages,
        Self::Invite,
        Self::Kick,
        Self::Ban,
        Self::Redact,
        Self::ChangeSettings,
    ];

    pub const LEVELS: [(i64, &'static str); 3] = [
        (0, "Default (0)"),
        (50, "Moderator (50)"),
        (100, "Admin (100)"),
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SendMessages => "Send messages",
            Self::Invite => "Invite members",
            Self::Kick => "Kick members",
            Self::Ban => "Ban members",
            Self::Redact => "Delete messages",
            Self::ChangeSettings => "Change settings",
        }
    }

    pub fn get(self, p: &RoomPermissions) -> i64 {
        match self {
            Self::SendMessages => p.send_messages,
            Self::Invite => p.invite,
            Self::Kick => p.kick,
            Self::Ban => p.ban,
            Self::Redact => p.redact,
            Self::ChangeSettings => p.change_settings,
        }
    }

    pub fn set(self, p: &mut RoomPermissions, value: i64) {
        match self {
            Self::SendMessages => p.send_messages = value,
            Self::Invite => p.invite = value,
            Self::Kick => p.kick = value,
            Self::Ban => p.ban = value,
            Self::Redact => p.redact = value,
            Self::ChangeSettings => p.change_settings = value,
        }
    }
}

/// Checks power-level cap and non-creator self-lockout before sending permission updates.
pub fn validate_permissions_draft(
    details: &RoomDetails,
    draft: &PermissionsEdit,
) -> Result<(), String> {
    if !details.settings_power.can_permissions {
        return Err("You do not have permission to edit room permissions.".to_owned());
    }
    for action in PermAction::ALL {
        let value = action.get(&draft.next);
        if value != action.get(&draft.shown)
            && !details.own_is_creator
            && value > details.own_power_level
        {
            return Err(format!(
                "You cannot set a permission above your own level ({}).",
                details.own_power_level
            ));
        }
    }
    let effective_pl_req = if details.permissions.explicit_power_levels_rule {
        details.permissions.power_levels_event_level
    } else if draft.next.change_settings == draft.shown.change_settings {
        // Left alone, it stays what it is by now.
        details.permissions.change_settings
    } else {
        draft.next.change_settings
    };
    if !details.own_is_creator && effective_pl_req > details.own_power_level {
        return Err("That change would lock you out of editing room permissions.".to_owned());
    }
    Ok(())
}

/// Interactive Room Settings subview opened from an [`InfoRow::Setting`].
#[derive(Clone)]
pub enum SettingSubview {
    JoinRule {
        selected: usize,
    },
    /// The spaces whose members may join, for a join `rule` that names some. `focus`: 0
    /// the list, 1 save, 2 back.
    JoinSpaces {
        rule: RoomJoinRule,
        rows: Vec<SpaceChoice>,
        selected: usize,
        focus: usize,
        error: Option<String>,
    },
    GuestAccess {
        selected: usize,
    },
    /// What being in the public directory means, before the room is listed there: `focus`
    /// 1 lists it, 2 cancels. The text scrolls as the upgrade's does.
    ListConfirm {
        focus: usize,
        scroll: usize,
    },
    History {
        selected: usize,
    },
    EncryptConfirm {
        confirm: LineEdit,
        focus: usize,
        error: Option<String>,
    },
    Picture {
        /// The path typed or dropped; in the browser the name of the picture picked.
        path: LineEdit,
        focus: usize,
        error: Option<String>,
        notice: Option<String>,
        /// In the browser: the picture picked (or pasted, or dropped), checked, waiting
        /// for Set picture.
        picked: Option<crate::files::Source>,
    },
    Addresses {
        input: LineEdit,
        focus: usize,
        selected: usize,
        error: Option<String>,
        notice: Option<String>,
    },
    Permissions {
        draft: PermissionsEdit,
        selected: usize,
        error: Option<String>,
    },
    /// What an upgrade does, and the two buttons: `focus` 1 upgrades, 2 cancels. The
    /// text scrolls where the window is too low for it (`scroll`: its first row shown,
    /// kept in bounds when drawn).
    UpgradeConfirm {
        focus: usize,
        error: Option<String>,
        scroll: usize,
    },
}

impl std::fmt::Debug for SettingSubview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::JoinRule { .. } => "SettingSubview::JoinRule",
            Self::JoinSpaces { .. } => "SettingSubview::JoinSpaces",
            Self::GuestAccess { .. } => "SettingSubview::GuestAccess",
            Self::ListConfirm { .. } => "SettingSubview::ListConfirm",
            Self::History { .. } => "SettingSubview::History",
            Self::EncryptConfirm { .. } => "SettingSubview::EncryptConfirm",
            Self::Picture { .. } => "SettingSubview::Picture",
            Self::Addresses { .. } => "SettingSubview::Addresses",
            Self::Permissions { .. } => "SettingSubview::Permissions",
            Self::UpgradeConfirm { .. } => "SettingSubview::UpgradeConfirm",
        })
    }
}

/// What the user was asked to confirm by doing it a second time.
#[derive(Clone, PartialEq, Eq)]
pub enum Confirm {
    Leave,
    /// Remove the member with this user id.
    Remove(String),
    /// Decline the incoming knock request from this user id.
    DeclineKnock(String),
    /// Unban the member with this user id.
    Unban(String),
    /// Ignore the member with this user id.
    Ignore(String),
    /// Stop ignoring the member with this user id.
    Unignore(String),
    /// There is no direct chat with this user yet: create one and invite them.
    NewChat(String),
    /// Take this room out of the space with this id, the one the room list is narrowed to.
    RemoveFromSpace(String),
    /// Take the room with this id out of this space.
    RemoveChild(String),
}

/// Hand-written: who it is about stays out of logs.
impl std::fmt::Debug for Confirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Leave => "Confirm::Leave",
            Self::Remove(_) => "Confirm::Remove",
            Self::DeclineKnock(_) => "Confirm::DeclineKnock",
            Self::Unban(_) => "Confirm::Unban",
            Self::Ignore(_) => "Confirm::Ignore",
            Self::Unignore(_) => "Confirm::Unignore",
            Self::NewChat(_) => "Confirm::NewChat",
            Self::RemoveFromSpace(_) => "Confirm::RemoveFromSpace",
            Self::RemoveChild(_) => "Confirm::RemoveChild",
        })
    }
}

/// Inline reason prompt for banning the selected member or knocker inside room info.
#[derive(Clone)]
pub struct BanPrompt {
    pub user_id: String,
    pub name: String,
    pub reason: LineEdit,
    pub knock: bool,
}

impl BanPrompt {
    pub fn new(user_id: String, name: String) -> Self {
        Self {
            user_id,
            name,
            reason: LineEdit::new().with_max_bytes(256),
            knock: false,
        }
    }

    pub fn for_knock(user_id: String, name: String) -> Self {
        Self {
            knock: true,
            ..Self::new(user_id, name)
        }
    }
}

impl std::fmt::Debug for BanPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BanPrompt({} reason bytes)", self.reason.as_str().len())
    }
}

/// Inline role picker for a member row (`Admin` / `Moderator` / `Default`, and the level they
/// have where it is none of these).
#[derive(Clone)]
pub struct RoleChooser {
    pub user_id: String,
    pub name: String,
    pub current_level: i64,
    pub is_self: bool,
    /// What we are in the room ourselves.
    pub own: Own,
    pub options: Vec<(i64, &'static str)>,
    pub selected: usize,
    /// First line of the options shown, where not all of them fit (as of the last draw).
    pub scroll: usize,
}

impl std::fmt::Debug for RoleChooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RoleChooser(current: {}, self: {}, admins: {})",
            self.current_level, self.is_self, self.own.admins
        )
    }
}

/// What is open on top of the rows of Room info or user info. That is one thing at most, the one
/// that is drawn there and that the keys are for: what opens takes the place of what was open.
#[derive(Clone, Default)]
pub enum OnTop {
    #[default]
    Nothing,
    /// The name, the topic or our own name, while it is typed in its row.
    Field(InfoRow, LineEdit),
    /// The reason for a ban, while it is typed.
    Reason(BanPrompt),
    /// The roles to choose one from for somebody.
    Roles(RoleChooser),
    /// The page of one of the room's settings.
    Page(SettingSubview),
}

impl OnTop {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Nothing)
    }

    /// Whether the rows below can be used. What is chosen or typed about somebody closes then;
    /// a row that is typed in keeps the keys and the clicks, and a page covers them all.
    pub fn leaves_the_rows(&self) -> bool {
        match self {
            Self::Nothing | Self::Reason(_) | Self::Roles(_) => true,
            Self::Field(..) | Self::Page(_) => false,
        }
    }

    /// The reason or the list of roles closes, if that is what is open.
    pub fn close_about_them(&mut self) {
        if matches!(self, Self::Reason(_) | Self::Roles(_)) {
            *self = Self::Nothing;
        }
    }

    /// The row that is typed in, and what.
    pub fn field(&self) -> Option<(InfoRow, &LineEdit)> {
        match self {
            Self::Field(row, typed) => Some((*row, typed)),
            Self::Nothing | Self::Reason(_) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn field_mut(&mut self) -> Option<(InfoRow, &mut LineEdit)> {
        match self {
            Self::Field(row, typed) => Some((*row, typed)),
            Self::Nothing | Self::Reason(_) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn reason(&self) -> Option<&BanPrompt> {
        match self {
            Self::Reason(prompt) => Some(prompt),
            Self::Nothing | Self::Field(..) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn reason_mut(&mut self) -> Option<&mut BanPrompt> {
        match self {
            Self::Reason(prompt) => Some(prompt),
            Self::Nothing | Self::Field(..) | Self::Roles(_) | Self::Page(_) => None,
        }
    }

    pub fn roles(&self) -> Option<&RoleChooser> {
        match self {
            Self::Roles(chooser) => Some(chooser),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Page(_) => None,
        }
    }

    pub fn roles_mut(&mut self) -> Option<&mut RoleChooser> {
        match self {
            Self::Roles(chooser) => Some(chooser),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Page(_) => None,
        }
    }

    pub fn page(&self) -> Option<&SettingSubview> {
        match self {
            Self::Page(page) => Some(page),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Roles(_) => None,
        }
    }

    pub fn page_mut(&mut self) -> Option<&mut SettingSubview> {
        match self {
            Self::Page(page) => Some(page),
            Self::Nothing | Self::Field(..) | Self::Reason(_) | Self::Roles(_) => None,
        }
    }
}

/// Said where a list of roles does not offer what can be given now.
pub const OTHER_ROLES: &str = "The roles that you can give have changed.";

impl RoleChooser {
    pub fn new(who: &Person, own: Own) -> Self {
        let roles = [(100, "Admin"), (50, "Moderator"), (0, "Default")];
        let mut options: Vec<(i64, &'static str)> = roles
            .into_iter()
            .filter(|(lvl, _)| own.creator || own.level >= *lvl)
            .collect();
        // The level they have is always one of them, and highlighted: whoever opens the list
        // and presses Enter changes nothing.
        let current = who.level;
        let selected = match options.iter().position(|(lvl, _)| *lvl == current) {
            Some(at) => at,
            None => {
                let above = options.iter().filter(|(lvl, _)| *lvl > current).count();
                let name = roles.iter().find(|(lvl, _)| *lvl == current);
                // Without a role to give there is no list.
                if !options.is_empty() {
                    options.insert(above, (current, name.map_or("Custom", |(_, name)| *name)));
                }
                above
            }
        };
        Self {
            user_id: who.user_id.clone(),
            name: who.name.clone(),
            current_level: current,
            is_self: who.own,
            own,
            options,
            selected,
            scroll: 0,
        }
    }

    /// Whether `level` is one of the roles in the list.
    pub fn offers(&self, level: i64) -> bool {
        self.options.iter().any(|(offered, _)| *offered == level)
    }

    /// Takes what they are now, `who`, and what we are, `own`. Gives what to say where the list
    /// is to close instead: other roles can be given than those it shows, and a highlight or a
    /// tap would end on another one than the one meant; or nothing was chosen yet, and Enter
    /// would no longer leave them what they are.
    pub fn follow(&mut self, who: &Person, own: Own) -> Option<String> {
        let now = Self::new(who, own);
        let changed = now.current_level != self.current_level;
        let untouched = self.chosen().map(|(level, _)| level) == Some(self.current_level);
        if now.options != self.options || (changed && untouched) {
            return Some(match (changed, self.is_self) {
                (true, true) => "Your role has changed.".to_owned(),
                (true, false) => "Their role has changed.".to_owned(),
                (false, _) => OTHER_ROLES.to_owned(),
            });
        }
        (self.current_level, self.own) = (now.current_level, own);
        None
    }

    pub fn step(&mut self, delta: isize) {
        if self.options.is_empty() {
            return;
        }
        let max = (self.options.len() - 1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn chosen(&self) -> Option<(i64, &'static str)> {
        self.options.get(self.selected).copied()
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index < self.options.len() {
            self.selected = index;
            true
        } else {
            false
        }
    }

    pub fn needs_last_admin_confirm(&self, new_level: i64) -> bool {
        self.is_self && self.current_level >= 100 && new_level < 100 && self.own.admins <= 1
    }

    /// What is asked before they get `level`, if anything is. We can lower somebody again only
    /// while we stand above them, as the creator of a room always does.
    pub fn asks(&self, level: i64) -> Option<RoleAsks> {
        if self.needs_last_admin_confirm(level) {
            return Some(RoleAsks::LastAdmin);
        }
        let for_good = !self.own.creator && level >= self.own.level;
        let raises = !self.is_self && level != self.current_level && (level >= 100 || for_good);
        raises.then_some(RoleAsks::Raises { for_good })
    }
}

/// What is asked before a role is given: see [`RoleChooser::asks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleAsks {
    /// We are the last admin, and would be none any more.
    LastAdmin,
    /// Somebody else becomes an admin, or stands as high as we do: then it is for good, for us.
    Raises { for_good: bool },
}

/// The answer the room info view is waiting for. Any other answer leaves it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    /// A direct chat to open, by the number of the request.
    Chat(u64),
    Change(crate::matrix::Change),
    /// A step on a person, by the number of the request.
    Step(u64),
    /// Somebody to be ignored, or no longer, by the number of the request.
    Ignore(u64),
    /// Someone who asked to join to be let in, by the number of the request: the next one
    /// can be accepted while this answer is still to come.
    Accept(u64),
    Leave,
    /// A change of a space, by the number of the request.
    Space(u64),
    /// An upgrade of the room, by the number of the request: the new room is opened.
    Upgrade(u64),
}

/// A space as the room info of a room in it needs it: the one the room list is
/// narrowed to.
#[derive(Clone, PartialEq, Eq)]
pub struct SpaceRef {
    pub id: String,
    pub name: String,
    /// We may take rooms out of it.
    pub can_edit: bool,
}

impl std::fmt::Debug for SpaceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpaceRef(can_edit: {})", self.can_edit)
    }
}

/// The rows the room-info popup can move through, shared so drawing does not copy them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoRows(std::sync::Arc<[InfoRow]>);

impl std::ops::Deref for InfoRows {
    type Target = [InfoRow];

    fn deref(&self) -> &[InfoRow] {
        &self.0
    }
}

impl<const N: usize> PartialEq<[InfoRow; N]> for InfoRows {
    fn eq(&self, other: &[InfoRow; N]) -> bool {
        &*self.0 == other.as_slice()
    }
}

impl<const N: usize> PartialEq<&[InfoRow; N]> for InfoRows {
    fn eq(&self, other: &&[InfoRow; N]) -> bool {
        &*self.0 == other.as_slice()
    }
}

impl PartialEq<[InfoRow]> for InfoRows {
    fn eq(&self, other: &[InfoRow]) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&[InfoRow]> for InfoRows {
    fn eq(&self, other: &&[InfoRow]) -> bool {
        &*self.0 == *other
    }
}

impl PartialEq<Vec<InfoRow>> for InfoRows {
    fn eq(&self, other: &Vec<InfoRow>) -> bool {
        &*self.0 == other.as_slice()
    }
}

pub struct InfoRowsIter {
    rows: std::sync::Arc<[InfoRow]>,
    index: usize,
}

impl Iterator for InfoRowsIter {
    type Item = InfoRow;

    fn next(&mut self) -> Option<InfoRow> {
        let item = self.rows.get(self.index).copied()?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.rows.len().saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for InfoRowsIter {}

impl IntoIterator for InfoRows {
    type Item = InfoRow;
    type IntoIter = InfoRowsIter;

    fn into_iter(self) -> Self::IntoIter {
        InfoRowsIter {
            rows: self.0,
            index: 0,
        }
    }
}

#[derive(Clone)]
struct RowsKey {
    pending: bool,
    space: bool,
    can_add_to_space: bool,
    in_space: bool,
    settings_open: bool,
    filter: String,
    details_rev: u64,
    details_present: bool,
    notify: bool,
    can_rename: bool,
    can_set_topic: bool,
    can_invite: bool,
    knocks: usize,
    children: Option<usize>,
    image_packs: usize,
    members_ptr: usize,
    members_len: usize,
}

impl RowsKey {
    fn from_popup(popup: &InfoPopup) -> Self {
        let (
            details_present,
            notify,
            can_rename,
            can_set_topic,
            can_invite,
            knocks,
            children,
            image_packs,
            members_ptr,
            members_len,
        ) = match &popup.details {
            Some(d) => (
                true,
                d.notify.is_some(),
                d.can_rename,
                d.can_set_topic,
                d.can_invite,
                d.knock_requests.len(),
                d.space.as_ref().map(|s| s.children.len()),
                d.image_packs.len(),
                d.members.as_ptr() as usize,
                d.members.len(),
            ),
            None => (false, false, false, false, false, 0, None, 0, 0, 0),
        };
        Self {
            pending: popup.pending(),
            space: popup.space,
            can_add_to_space: popup.can_add_to_space,
            in_space: popup.in_space.is_some(),
            settings_open: popup.settings_open,
            filter: popup.filter.as_str().to_owned(),
            details_rev: popup.details_rev,
            details_present,
            notify,
            can_rename,
            can_set_topic,
            can_invite,
            knocks,
            children,
            image_packs,
            members_ptr,
            members_len,
        }
    }

    fn matches(&self, popup: &InfoPopup) -> bool {
        if self.pending != popup.pending()
            || self.space != popup.space
            || self.can_add_to_space != popup.can_add_to_space
            || self.in_space != popup.in_space.is_some()
            || self.settings_open != popup.settings_open
            || self.details_rev != popup.details_rev
            || self.filter != popup.filter.as_str()
        {
            return false;
        }
        match &popup.details {
            Some(d) => {
                self.details_present
                    && self.notify == d.notify.is_some()
                    && self.can_rename == d.can_rename
                    && self.can_set_topic == d.can_set_topic
                    && self.can_invite == d.can_invite
                    && self.knocks == d.knock_requests.len()
                    && self.children == d.space.as_ref().map(|s| s.children.len())
                    && self.image_packs == d.image_packs.len()
                    && self.members_ptr == d.members.as_ptr() as usize
                    && self.members_len == d.members.len()
            }
            None => !self.details_present,
        }
    }
}

#[derive(Clone)]
struct CachedRows {
    key: RowsKey,
    rows: InfoRows,
    builds: u64,
}

#[derive(Clone)]
pub struct InfoPopup {
    pub room_id: String,
    /// Name and kind as the room list has them, until the details arrive.
    pub name: String,
    pub kind: RoomKind,
    /// The room is a space: its rooms are listed, and what only fits a chat is left out.
    pub space: bool,
    /// The space the room list is narrowed to, if this room is directly in it.
    pub in_space: Option<SpaceRef>,
    /// There is a space this room could be put into.
    pub can_add_to_space: bool,
    /// The room is bridged to another network, as the room list knows: it is not
    /// upgraded from here.
    pub bridged: bool,
    pub details: Option<RoomDetails>,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// Narrows the member list.
    pub filter: LineEdit,
    /// The filter was typed last and matches nobody, so the selection is just where
    /// it was left: until a row is chosen, the filter's line is what is in view and
    /// the keys for a row go to the filter.
    pub blind: bool,
    /// Index into `Self::rows`. The highlighted row, unless none is: see `Self::current`.
    pub selected: usize,
    /// Keeps the keys and the clicks to the row that was seen as the rows change.
    pub guard: RowGuard,
    /// The same for the list of the room's addresses.
    pub address_guard: RowGuard,
    /// First line shown, and how many fit (as of the last draw).
    pub scroll: usize,
    pub page: usize,
    /// Ask the next draw to bring the selected row into view.
    pub reveal: bool,
    /// The first and last line of the selected row as of the last draw. `None` before the
    /// first.
    pub line: Option<(usize, usize)>,
    /// How it was drawn last: a row that asks stays where it was.
    pub drawn: Option<Drawn>,
    /// Whether the collapsible Room settings section above Members is expanded.
    pub settings_open: bool,
    /// What is typed, chosen or shown on top of the rows.
    pub on_top: OnTop,
    /// Whether the room is in the homeserver's public directory, as the server says.
    pub listed: Asked<bool>,
    /// Whether guests may join, as the server says: the sync does not bring it.
    pub guests: Asked<RoomGuestAccess>,
    /// A change is on its way to the server.
    pub busy: Option<&'static str>,
    /// Which answer ends `busy`.
    pub pending: Option<Pending>,
    /// By room of this space: the number of the newest request known here to suggest it, or
    /// no longer.
    pub suggested: HashMap<String, u64>,
    /// A row to select once it is there: some only exist when the details are in.
    pub wanted: Option<InfoRow>,
    /// Counts replacements of the room details so the row list knows when to rebuild.
    details_rev: u64,
    /// The popup's rows as last built, kept until one of their inputs changes.
    rows_cache: std::cell::RefCell<Option<CachedRows>>,
}

/// Hand-written: which room, names and topics stay out of logs.
impl std::fmt::Debug for InfoPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InfoPopup")
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl InfoPopup {
    pub fn new(room_id: &str, name: &str, kind: RoomKind) -> Self {
        Self {
            room_id: room_id.to_owned(),
            name: name.to_owned(),
            kind,
            space: false,
            in_space: None,
            can_add_to_space: false,
            bridged: false,
            details: None,
            error: None,
            notice: None,
            filter: LineEdit::new().with_max_bytes(FIELD_MAX),
            blind: false,
            selected: 0,
            guard: RowGuard::default(),
            address_guard: RowGuard::default(),
            scroll: 0,
            page: 10,
            reveal: true,
            line: None,
            drawn: None,
            settings_open: false,
            on_top: OnTop::Nothing,
            listed: Asked::default(),
            guests: Asked::default(),
            busy: None,
            pending: None,
            suggested: HashMap::new(),
            wanted: None,
            details_rev: 0,
            rows_cache: std::cell::RefCell::new(None),
        }
    }

    /// The info of a space.
    pub fn for_space(space_id: &str, name: &str) -> Self {
        Self {
            space: true,
            ..Self::new(space_id, name, RoomKind::Room)
        }
    }

    /// What the room list says about this room and the spaces. The selection stays on its
    /// row, and nothing is selected where the row is gone.
    pub fn set_space_context(&mut self, in_space: Option<SpaceRef>, can_add: bool) {
        if self.in_space == in_space && self.can_add_to_space == can_add {
            return;
        }
        let before = self.rows();
        self.in_space = in_space;
        self.can_add_to_space = can_add;
        self.rows_changed(&before);
    }

    /// The rows are other ones than `before`, of the same details: the highlight stays with
    /// its row.
    fn rows_changed(&mut self, before: &InfoRows) {
        let details = self.details.as_ref();
        let ids = RowId::all(before, details);
        let now = RowId::all(&self.rows(), details);
        self.selected = self.guard.changed(&ids, &now, self.selected);
    }

    /// Locks the view until the answer `pending` is there. What was chosen or typed about
    /// somebody closes, whatever it is that begins.
    pub fn wait_for(&mut self, pending: Pending, label: &'static str) {
        self.clear_subprompts();
        self.busy = Some(label);
        self.pending = Some(pending);
    }

    /// Whether `question` is about the row that is highlighted, and what it asks can be done
    /// there: a yes would be meant for it.
    pub fn question_stands(&self, question: &Confirm) -> bool {
        let Some(row) = self.current().filter(|_| self.busy.is_none()) else {
            return false;
        };
        let member = |user_id: &String| self.member(row).filter(|it| it.user_id == *user_id);
        // Without the room's permissions the rows go by the defaults.
        let pending = |details: &RoomDetails| details.permissions_pending;
        let known = !self.details.as_ref().is_some_and(pending);
        match question {
            Confirm::Leave => row == InfoRow::Leave,
            Confirm::Remove(user_id) => member(user_id).is_some_and(|it| known && it.removable),
            Confirm::Unban(user_id) => member(user_id).is_some_and(|it| known && it.unbannable),
            Confirm::Ignore(user_id) | Confirm::Unignore(user_id) | Confirm::NewChat(user_id) => {
                member(user_id).is_some()
            }
            Confirm::DeclineKnock(user_id) => self
                .knock_request(row)
                .is_some_and(|it| known && it.user_id == *user_id && it.declinable),
            Confirm::RemoveFromSpace(space_id) => {
                let this = |space: &SpaceRef| space.id == *space_id && space.can_edit;
                row == InfoRow::RemoveFromSpace && self.in_space.as_ref().is_some_and(this)
            }
            Confirm::RemoveChild(room_id) => {
                let this = |it: &SpaceChild| it.room_id == *room_id;
                known && self.can_edit_children() && self.child(row).is_some_and(this)
            }
        }
    }

    /// Whether `address` is the one that is highlighted among the room's, and can be deleted.
    pub fn may_delete(&self, address: &str) -> bool {
        let Some(SettingSubview::Addresses { selected, .. }) = self.on_top.page() else {
            return false;
        };
        let entries = self.details.as_ref().map(address_entries);
        let entry = self
            .address_guard
            .highlighted(*selected)
            .and_then(|at| entries?.into_iter().nth(at));
        self.busy.is_none()
            && self.setting_editable(RoomSetting::Addresses)
            && entry.is_some_and(|entry| entry.is_local && entry.alias == address)
    }

    /// The highlighted row asks something now: it comes into view, with room for the words.
    pub fn show_question(&mut self) {
        self.reveal = true;
        if let Some(drawn) = &mut self.drawn {
            drawn.asked = None;
        }
    }

    /// What is chosen or typed about the highlighted person closes.
    pub fn clear_subprompts(&mut self) {
        self.on_top.close_about_them();
    }

    /// What is typed where typing goes while a row or an address may ask something, and which
    /// field or button of the page has the focus.
    pub fn typed(&self) -> (&str, usize) {
        match self.on_top.page() {
            Some(SettingSubview::Addresses { input, focus, .. }) => (input.as_str(), *focus),
            _ => (self.filter.as_str(), 0),
        }
    }

    /// Ends the wait if `answer` is the one waited for.
    pub fn answered(&mut self, answer: Pending) -> bool {
        if self.pending != Some(answer) {
            return false;
        }
        self.pending = None;
        self.busy = None;
        true
    }

    pub fn invited(&self) -> bool {
        self.kind == RoomKind::Invite
    }

    pub fn knocked(&self) -> bool {
        self.kind == RoomKind::Knock
    }

    pub fn pending(&self) -> bool {
        self.kind.is_pending()
    }

    pub fn direct(&self) -> bool {
        !self.space
            && self
                .details
                .as_ref()
                .map_or(self.kind == RoomKind::Person, |details| details.direct)
    }

    /// The settings that apply: a space has no messages to encrypt and is no chat, and
    /// the rooms in it would stay with the old one if it were upgraded.
    pub fn settings(&self) -> Vec<RoomSetting> {
        RoomSetting::ALL
            .into_iter()
            .filter(|setting| {
                !self.space
                    || !matches!(
                        setting,
                        RoomSetting::Encryption | RoomSetting::Direct | RoomSetting::Upgrade
                    )
            })
            .collect()
    }

    /// Whether the room is bridged, as its bridges were found. Found bridged while the
    /// upgrade is being confirmed: the confirmation is withdrawn and says why, as
    /// [`Self::set_details`] does when the power to upgrade goes; an upgrade under way
    /// already is waited for.
    pub fn set_bridged(&mut self, bridged: bool) {
        self.bridged = bridged;
        let upgrading = matches!(self.pending, Some(Pending::Upgrade(_)));
        if bridged
            && !upgrading
            && matches!(
                self.on_top.page(),
                Some(SettingSubview::UpgradeConfirm { .. })
            )
        {
            self.on_top = OnTop::Nothing;
            self.error = Some(BRIDGED_NO_UPGRADE.to_owned());
        }
    }

    /// Why the room cannot be upgraded from here, if it cannot; `None` while its details
    /// are not in too (nothing can be done then anyway).
    pub fn upgrade_refused(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        if details.tombstoned {
            Some(UPGRADED_ALREADY)
        } else if details.permissions_pending {
            Some(PERMISSIONS_NOT_YET)
        } else if !details.settings_power.can_upgrade {
            Some(NO_UPGRADE_RIGHTS)
        } else if self.bridged {
            Some(BRIDGED_NO_UPGRADE)
        } else {
            None
        }
    }

    /// What the settings show of the server's is asked for with `request`.
    pub fn ask_access(&mut self, request: u64) {
        self.listed.ask(request);
        self.guests.ask(request);
    }

    /// The server's answer; one that is not waited for (any more) changes nothing.
    pub fn answer_access(
        &mut self,
        request: u64,
        listed: Result<bool, String>,
        guests: Result<RoomGuestAccess, String>,
    ) {
        self.listed.answer(request, listed);
        self.guests.answer(request, guests);
        // Listed meanwhile, from elsewhere: nothing is left to confirm. (Our own request
        // under way has an answer of its own.)
        if self.busy.is_none()
            && self.listed.known() == Some(&true)
            && matches!(self.on_top.page(), Some(SettingSubview::ListConfirm { .. }))
        {
            self.on_top = OnTop::Nothing;
            self.notice = Some("Listed in the public directory already.".to_owned());
        }
    }

    /// What the demo says: there is no server to ask.
    pub fn demo_access(&mut self) {
        self.listed.set(Ok(false));
        self.guests.set(Ok(RoomGuestAccess::Forbidden));
    }

    /// The worker that was asked is gone, and its answer with it.
    pub fn give_up_access(&mut self) {
        self.listed.give_up();
        self.guests.give_up();
    }

    /// Whether the server may well refuse to list the room: it is not known which power
    /// level it asks for, only that the common servers look at these two.
    pub fn listing_doubtful(&self) -> bool {
        self.details.as_ref().is_some_and(|details| {
            !details.settings_power.can_aliases || !details.settings_power.can_history
        })
    }

    /// Why this join rule cannot be chosen in this room, in a few words, if it cannot. The
    /// rule the room has already was possible, whatever is known of its version here.
    pub fn join_rule_refused(&self, rule: RoomJoinRule) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        if !rule.through_spaces() {
            // In a version not known here it is left to the server.
            let too_old = rule == RoomJoinRule::Knock
                && details.join_rule != Some(rule)
                && details.known_rules.is_some_and(|rules| !rules.knock);
            return too_old.then_some("needs room version 7 or newer");
        }
        if details.join_rule != Some(rule) {
            let Some(rules) = details.known_rules else {
                return Some("unknown room version");
            };
            if rule == RoomJoinRule::Restricted && !rules.restricted {
                return Some("needs room version 8 or newer");
            }
            if rule == RoomJoinRule::KnockRestricted && !rules.knock_restricted {
                return Some("needs room version 10 or newer");
            }
        }
        details.allow.locked.map(|lock| match lock {
            AllowLock::TooLong => "its list of spaces is too long",
            AllowLock::Unreadable => "its list of spaces can't be read",
        })
    }

    /// Why who can join is not changed here though the user may do so, if it is not.
    pub fn join_rule_locked(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        let rule = details.join_rule?;
        if !RoomJoinRule::EDITABLE.contains(&rule) {
            return Some(
                "This room uses a private or custom join rule that cannot be edited here.",
            );
        }
        details
            .allow
            .locked
            .filter(|_| rule.through_spaces())
            .map(AllowLock::reason)
    }

    /// The rooms of the space, if this is one and they are known.
    pub fn children(&self) -> &[SpaceChild] {
        self.details
            .as_ref()
            .and_then(|details| details.space.as_ref())
            .map_or(&[], |space| space.children.as_slice())
    }

    /// The server answered `request`: `taken`, and then the room `child_id` of this space is
    /// suggested from now on, or no longer. Not if something newer is known of that room: the
    /// answer to what an earlier window on the space asked for may come after it.
    pub fn suggest(&mut self, request: u64, child_id: &str, on: bool, taken: bool) {
        let newest = self.suggested.get(child_id).copied().unwrap_or_default();
        if request < newest {
            return;
        }
        if !taken {
            // An earlier one that the server takes counts again, even if its answer comes after
            // the details were fetched anew. They may be older than somebody else's change then,
            // until they are fetched the next time.
            self.suggested.remove(child_id);
            return;
        }
        self.suggested.insert(child_id.to_owned(), request);
        let space = self.details.as_mut().and_then(|it| it.space.as_mut());
        let children = space.map_or(&mut [][..], |space| &mut space.children[..]);
        if let Some(child) = children.iter_mut().find(|child| child.room_id == child_id) {
            child.suggested = on;
        }
    }

    /// We may put rooms into this space and take them out.
    pub fn can_edit_children(&self) -> bool {
        self.details
            .as_ref()
            .and_then(|details| details.space.as_ref())
            .is_some_and(|space| space.can_edit)
    }

    pub fn child(&self, row: InfoRow) -> Option<&SpaceChild> {
        if let InfoRow::Child(index) = row {
            self.children().get(index)
        } else {
            None
        }
    }

    pub fn selected_child(&self) -> Option<&SpaceChild> {
        self.child(self.current()?)
    }

    /// The selectable rows, top to bottom: what can be done, then the members that
    /// pass the filter. Rebuilt only when one of those inputs changes.
    pub fn rows(&self) -> InfoRows {
        let mut slot = self.rows_cache.borrow_mut();
        if let Some(cached) = slot.as_ref()
            && cached.key.matches(self)
        {
            return cached.rows.clone();
        }
        let builds = slot.as_ref().map_or(0, |cached| cached.builds) + 1;
        let rows = InfoRows(self.compute_rows().into());
        *slot = Some(CachedRows {
            key: RowsKey::from_popup(self),
            rows: rows.clone(),
            builds,
        });
        rows
    }

    #[cfg(test)]
    pub(crate) fn rows_build_count(&self) -> u64 {
        self.rows_cache
            .borrow()
            .as_ref()
            .map_or(0, |cached| cached.builds)
    }

    fn compute_rows(&self) -> Vec<InfoRow> {
        let mut rows = Vec::new();
        if !self.pending() {
            // A space is not in the room list and has no messages of its own.
            if !self.space {
                rows.push(InfoRow::Favourite);
                rows.push(InfoRow::LowPriority);
                rows.push(InfoRow::Pinned);
                rows.push(InfoRow::Gallery);
            }
            if let Some(details) = &self.details {
                if details.notify.is_some() && !self.space {
                    rows.push(InfoRow::Notify);
                }
                if details.can_rename {
                    rows.push(InfoRow::Name);
                }
                if details.can_set_topic {
                    rows.push(InfoRow::Topic);
                }
                if details.can_invite {
                    rows.push(InfoRow::Invite);
                }
                if !self.space {
                    rows.push(InfoRow::OwnName);
                }
            }
            if self.can_add_to_space {
                rows.push(InfoRow::AddToSpace);
            }
            if self.in_space.is_some() {
                rows.push(InfoRow::RemoveFromSpace);
            }
        }
        rows.push(InfoRow::Leave);
        if !self.pending()
            && let Some(details) = &self.details
        {
            rows.extend((0..details.knock_requests.len()).map(InfoRow::KnockRequest));
            if let Some(space) = &details.space {
                rows.push(InfoRow::AddChild);
                rows.extend((0..space.children.len()).map(InfoRow::Child));
            }
            rows.extend((0..details.image_packs.len()).map(InfoRow::ImagePack));
            rows.push(InfoRow::SettingsToggle);
            if self.settings_open {
                rows.extend(self.settings().into_iter().map(InfoRow::Setting));
            }
        }
        if let Some(details) = &self.details {
            if self.filter.is_empty() {
                rows.extend((0..details.members.len()).map(InfoRow::Member));
            } else {
                let needle = self.filter.to_lowercase();
                let mut lower_buf = String::new();
                let mut matches_needle = |s: &str| {
                    lower_buf.clear();
                    if s.is_ascii() {
                        lower_buf.push_str(s);
                        lower_buf.make_ascii_lowercase();
                    } else {
                        lower_buf.push_str(&s.to_lowercase());
                    }
                    lower_buf.contains(&needle)
                };
                for (index, member) in details.members.iter().enumerate() {
                    if matches_needle(&member.name) || matches_needle(&member.user_id) {
                        rows.push(InfoRow::Member(index));
                    }
                }
            }
        }
        rows
    }

    /// The highlighted row: none where the one that was is gone, until the user chooses.
    pub fn current(&self) -> Option<InfoRow> {
        let rows = self.rows();
        let at = self.guard.highlighted(self.selected)?;
        rows.get(at.min(rows.len().saturating_sub(1))).copied()
    }

    pub fn knock_request(&self, row: InfoRow) -> Option<&RoomKnockRequest> {
        if let InfoRow::KnockRequest(index) = row {
            self.details.as_ref()?.knock_requests.get(index)
        } else {
            None
        }
    }

    /// What accepting a request to join gives away, in a line for above them.
    pub fn accepting_shares(&self) -> Option<&'static str> {
        let details = self.details.as_ref()?;
        (details.newcomers_read_past && details.knock_requests.iter().any(|req| req.acceptable))
            .then_some(ACCEPTED_READ_PAST)
    }

    pub fn selected_knock_request(&self) -> Option<&RoomKnockRequest> {
        self.knock_request(self.current()?)
    }

    pub fn image_pack(&self, row: InfoRow) -> Option<&RoomImagePackInfo> {
        if let InfoRow::ImagePack(index) = row {
            self.details.as_ref()?.image_packs.get(index)
        } else {
            None
        }
    }

    pub fn member(&self, row: InfoRow) -> Option<&RoomMember> {
        if let InfoRow::Member(index) = row {
            self.details.as_ref()?.members.get(index)
        } else {
            None
        }
    }

    pub fn selected_member(&self) -> Option<&RoomMember> {
        self.member(self.current()?)
    }

    /// Whom `step` would be about: `user_id`, or else who is highlighted, where the step is one
    /// for such a row.
    pub fn person(&self, step: PersonStep, user_id: Option<&str>) -> Option<Person> {
        let details = self.details.as_ref()?;
        let known = !details.permissions_pending;
        match step {
            PersonStep::Accept | PersonStep::Decline | PersonStep::BanKnock => match user_id {
                Some(id) => details.knock_requests.iter().find(|it| it.user_id == id),
                None => self.selected_knock_request(),
            }
            .map(|request| Person {
                name: self.label(&request.user_id),
                ..Person::from_knock(request, known)
            }),
            PersonStep::Remove
            | PersonStep::Ban
            | PersonStep::Unban
            | PersonStep::Role
            | PersonStep::Ignore
            | PersonStep::Unignore => match user_id {
                Some(id) => details.members.iter().find(|it| it.user_id == id),
                None => self.selected_member(),
            }
            .map(|member| Person {
                name: self.label(&member.user_id),
                ..Person::from_member(member, known)
            }),
        }
    }

    /// What somebody in the room is called, or who asks to join. Empty where they have no name,
    /// or are not there.
    pub fn name_of(&self, user_id: &str) -> &str {
        let Some(details) = &self.details else {
            return "";
        };
        let members = details.members.iter().map(|it| (&it.user_id, &it.name));
        let requests = details.knock_requests.iter();
        let mut everybody = members.chain(requests.map(|it| (&it.user_id, &it.name)));
        everybody
            .find(|(id, _)| *id == user_id)
            .map_or("", |(_, name)| name.as_str())
    }

    /// The same, with their ID where somebody else there goes by the same name, and their ID
    /// where they have none.
    pub fn label(&self, user_id: &str) -> String {
        let Some(details) = &self.details else {
            return user_id.to_owned();
        };
        let members = details.members.iter().map(|it| (&it.user_id, &it.name));
        let requests = details
            .knock_requests
            .iter()
            .map(|it| (&it.user_id, &it.name));
        let name = self.name_of(user_id);
        if name.is_empty() {
            return user_id.to_owned();
        }
        let mut others = members.chain(requests).filter(|(id, _)| *id != user_id);
        match others.any(|(_, other)| other == name) {
            true => disambiguated(name, user_id),
            false => name.to_owned(),
        }
    }

    /// What we are in the room ourselves.
    pub fn own_rank(&self) -> Own {
        let own = |details: &RoomDetails| Own {
            creator: details.own_is_creator,
            level: details.own_power_level,
            admins: details.admin_count,
        };
        self.details.as_ref().map(own).unwrap_or_default()
    }

    /// Selects `row` if it is shown; before the details are in, as soon as it is.
    pub fn select(&mut self, row: InfoRow) {
        if let Some(at) = self.rows().iter().position(|r| *r == row) {
            if at != self.selected {
                self.clear_subprompts();
            }
            self.point_at(at);
            self.reveal = true;
        } else if self.details.is_none() {
            self.wanted = Some(row);
        }
    }

    /// The row at `at` is highlighted.
    pub fn point_at(&mut self, at: usize) {
        self.selected = at;
        self.blind = false;
        self.guard.chosen(at);
    }

    pub fn step(&mut self, delta: isize) {
        self.notice = None;
        self.clear_subprompts();
        // The user has chosen for themselves.
        self.wanted = None;
        let was_blind = std::mem::take(&mut self.blind);
        // Up from the first row: what stands above it (name, topic, facts) comes
        // back into view; in a low window the rows alone can fill it. (Not while the
        // row itself was out of view behind a filter: then it is shown first.)
        let on_the_first = delta < 0 && self.selected == 0 && !was_blind && !self.guard.nobody();
        if on_the_first {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        }
        // Then too: the row the user meant may just have gone.
        let len = self.rows().len();
        self.selected = self.guard.step(self.selected, delta, len);
        self.reveal = !on_the_first;
    }

    /// A key moves through the rows.
    pub fn go(&mut self, to: Move) {
        if to.is_page() {
            self.guard.paging();
        }
        // The row at the edge of one page is on the next one, too.
        self.step(to.rows(self.page.saturating_sub(1)));
        if to == Move::First {
            // All the way: what stands above the first row, too.
            self.scroll = 0;
            self.reveal = false;
        }
    }

    /// Mutates the member filter in place; when the text changes, the first match gets the selection.
    pub fn apply_filter(&mut self, edit: impl FnOnce(&mut LineEdit) -> EditOutcome) -> EditOutcome {
        let before = self.current();
        let outcome = edit(&mut self.filter);
        if outcome.changed() {
            self.after_filter_change(before);
        }
        outcome
    }

    fn after_filter_change(&mut self, before: Option<InfoRow>) {
        self.clear_subprompts();
        let rows = self.rows();
        let wanted = if self.filter.is_empty() {
            // Emptied: the selection stays where it was.
            rows.iter().position(|r| Some(*r) == before)
        } else {
            rows.iter().position(|r| matches!(r, InfoRow::Member(_)))
        };
        self.guard.narrowed();
        self.blind = !self.filter.is_empty() && wanted.is_none();
        self.selected = wanted.unwrap_or(self.selected.min(rows.len().saturating_sub(1)));
        self.reveal = true;
    }

    /// Whether the filter's line is in view rather than the selected row: see `blind`.
    pub fn typing_blind(&self) -> bool {
        self.blind
            && !self.filter.is_empty()
            && self.on_top.field().is_none()
            && !matches!(self.current(), Some(InfoRow::Member(_)))
    }

    /// The arrows are for the highlighted row, whatever stands in the filter.
    pub fn row_has_arrows(&self) -> bool {
        !self.typing_blind()
            && matches!(
                self.current(),
                Some(InfoRow::Notify | InfoRow::SettingsToggle | InfoRow::ImagePack(_))
            )
    }

    /// Changes the member filter; the first match gets the selection.
    pub fn set_filter(&mut self, filter: String) {
        self.apply_filter(|edit| {
            if edit.as_str() == filter {
                EditOutcome::Ignored
            } else {
                edit.set(filter);
                EditOutcome::Changed
            }
        });
    }

    /// Takes new details, keeping the selection on the same row (members move when
    /// the list is reloaded).
    pub fn set_details(&mut self, details: RoomDetails) {
        let rows_before = self.rows();
        self.name.clone_from(&details.name);
        let details_before = self.details.replace(details);
        self.details_rev = self.details_rev.wrapping_add(1);
        // What we no longer have the right to do is withdrawn. (A question has a rule of its
        // own: [`Self::question_stands`].)
        let mut on_top = std::mem::take(&mut self.on_top);
        let who = |step, user_id: &str| self.person(step, Some(user_id));
        if let Some(why) = person::follow(&mut on_top, self.own_rank(), who) {
            self.error = Some(why);
        }
        self.on_top = on_top;
        let Some(details) = self.details.as_ref() else {
            return;
        };
        let allowed = match self.on_top.field().map(|(row, _)| row) {
            Some(InfoRow::Name) => details.can_rename,
            Some(InfoRow::Topic) => details.can_set_topic,
            _ => true,
        };
        if !allowed {
            self.on_top = OnTop::Nothing;
            self.error = Some("You are no longer allowed to change this.".to_owned());
        }
        // The upgrade under way closes the room itself: its answer is waited for.
        let upgrading = matches!(self.pending, Some(Pending::Upgrade(_)));
        match self.on_top.page_mut() {
            Some(SettingSubview::JoinRule { .. } | SettingSubview::JoinSpaces { .. })
                if !details.settings_power.can_join_rule =>
            {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to change who can join.".to_owned());
            }
            Some(SettingSubview::JoinSpaces { rows, selected, .. }) => {
                if let Some(lock) = details.allow.locked {
                    self.on_top = OnTop::Nothing;
                    self.error = Some(lock.reason().to_owned());
                } else {
                    follow_allow(rows, &details.allow);
                    *selected = (*selected).min(rows.len().saturating_sub(1));
                }
            }
            Some(SettingSubview::GuestAccess { .. }) if !details.settings_power.can_guests => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to change guest access.".to_owned());
            }
            Some(SettingSubview::History { .. }) if !details.settings_power.can_history => {
                self.on_top = OnTop::Nothing;
                self.error =
                    Some("You are no longer allowed to change history visibility.".to_owned());
            }
            Some(SettingSubview::EncryptConfirm { .. }) if details.encrypted == Some(true) => {
                self.on_top = OnTop::Nothing;
                self.notice = Some("Encryption is already enabled in this room.".to_owned());
            }
            Some(SettingSubview::EncryptConfirm { .. }) if !details.settings_power.can_encrypt => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to turn on encryption.".to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if upgrading => {}
            Some(SettingSubview::UpgradeConfirm { .. }) if details.tombstoned => {
                self.on_top = OnTop::Nothing;
                self.notice = Some(UPGRADED_ALREADY.to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if details.permissions_pending => {
                self.on_top = OnTop::Nothing;
                self.error = Some(PERMISSIONS_NOT_YET.to_owned());
            }
            Some(SettingSubview::UpgradeConfirm { .. }) if !details.settings_power.can_upgrade => {
                self.on_top = OnTop::Nothing;
                self.error = Some("You are no longer allowed to upgrade this room.".to_owned());
            }
            Some(SettingSubview::Picture { .. }) if !details.settings_power.can_avatar => {
                self.on_top = OnTop::Nothing;
                self.error =
                    Some("You are no longer allowed to change the room picture.".to_owned());
            }
            Some(SettingSubview::Addresses { selected, .. }) => {
                let entries = address_entries(details);
                let before = details_before.as_ref().map(address_entries);
                let names = |entries: &[AddressEntry]| -> Vec<String> {
                    entries.iter().map(|entry| entry.alias.clone()).collect()
                };
                let before = names(&before.unwrap_or_default());
                let now = names(&entries);
                *selected = self.address_guard.changed(&before, &now, *selected);
            }
            Some(SettingSubview::Permissions { draft, .. })
                if !details.settings_power.can_permissions =>
            {
                *draft = PermissionsEdit::of(details.permissions);
            }
            _ => {}
        }
        let before = RowId::all(&rows_before, details_before.as_ref());
        let now = RowId::all(&self.rows(), self.details.as_ref());
        self.selected = self.guard.changed(&before, &now, self.selected);
        if details_before.is_none() {
            // They were loaded: what stood there before was no list of the room's yet.
            self.guard.loaded();
        }
        if let Some(row) = self.wanted.take() {
            self.select(row);
        }
    }

    pub fn scroll_by(&mut self, lines: isize) {
        match self.on_top.page_mut() {
            // These texts scroll on their own (kept in bounds when drawn).
            Some(
                SettingSubview::UpgradeConfirm { scroll, .. }
                | SettingSubview::ListConfirm { scroll, .. },
            ) => {
                *scroll = scroll.saturating_add_signed(lines);
                return;
            }
            // The list follows its selection.
            Some(SettingSubview::JoinSpaces { rows, selected, .. }) => {
                *selected = selected
                    .saturating_add_signed(lines)
                    .min(rows.len().saturating_sub(1));
                return;
            }
            _ => {}
        }
        self.scroll = (self.scroll as isize + lines).max(0) as usize;
        self.reveal = false;
        self.drawn = None;
    }

    /// How leaving is called for this kind of room.
    pub fn leave_label(&self) -> &'static str {
        if self.invited() {
            "Decline invitation"
        } else if self.knocked() {
            "Withdraw request"
        } else if self.direct() {
            "Leave this chat"
        } else if self.space {
            "Leave space"
        } else {
            "Leave room"
        }
    }

    /// The question before leaving: the keys first, so that a narrow window cuts the
    /// explanation and not them. `Self::confirm_keys` is the part that must fit.
    pub fn leave_confirm(&self, touch: bool) -> String {
        let again = enter_or_tap(touch);
        if self.invited() {
            return format!("{again} again to decline, Esc to keep it");
        }
        if self.knocked() {
            return format!("{again} again to withdraw, Esc to keep waiting");
        }
        // What else is left stands before what is good to know.
        let older = match &self.details {
            Some(details) if details.older_rooms => " · its older versions are left, too",
            Some(_) | None => "",
        };
        let more = if self.space {
            "the rooms in it are not left"
        } else {
            "this device forgets the room"
        };
        format!("{again} again to leave, Esc to stay{older} · {more}")
    }

    /// The user opens or closes "Room settings". What stands below has other numbers then.
    pub fn show_settings(&mut self, open: bool) {
        let mut rows = self.rows().into_iter();
        let toggle = rows.position(|row| row == InfoRow::SettingsToggle);
        self.settings_open = open;
        self.guard.renumbered(toggle.map_or(0, |row| row + 1));
        self.reveal = true;
    }

    /// The room list's view of the room changed (an invitation was accepted, say).
    pub fn set_kind(&mut self, kind: RoomKind) {
        let was_pending = self.pending();
        let before = self.rows();
        self.kind = kind;
        if was_pending != self.pending() {
            self.on_top = OnTop::Nothing;
            self.settings_open = false;
            self.listed = Asked::default();
            self.guests = Asked::default();
            self.notice = None;
            self.rows_changed(&before);
            self.reveal = true;
        }
    }

    /// Whether the viewer can edit `setting` given cached details and power levels.
    pub fn setting_editable(&self, setting: RoomSetting) -> bool {
        let Some(details) = &self.details else {
            return false;
        };
        match setting {
            RoomSetting::JoinRule => {
                details.settings_power.can_join_rule && self.join_rule_locked().is_none()
            }
            RoomSetting::GuestAccess => details.settings_power.can_guests,
            // Who may list a room is each server's own rule (some ask for a power level,
            // each for another, and let their admins do it without): it is asked, and
            // may say no. Only what is not known cannot be changed.
            RoomSetting::Directory => self.listed.known().is_some(),
            RoomSetting::History => details.settings_power.can_history,
            RoomSetting::Encryption => {
                details.encrypted == Some(false) && details.settings_power.can_encrypt
            }
            RoomSetting::Picture => details.settings_power.can_avatar,
            RoomSetting::Addresses => details.settings_power.can_aliases,
            RoomSetting::Direct => true,
            RoomSetting::Permissions => details.settings_power.can_permissions,
            RoomSetting::Upgrade => !self.space && self.upgrade_refused().is_none(),
        }
    }
}

/// What a question calls the second press that says yes. `touch`: the key bar is shown, and
/// the user has tapped the row.
pub fn enter_or_tap(touch: bool) -> &'static str {
    if touch { "Tap" } else { "Enter" }
}

/// The part of a confirmation that names the keys: `prompt` up to its first `·`.
pub fn confirm_keys(prompt: &str) -> &str {
    prompt.split('·').next().unwrap_or(prompt).trim_end()
}

/// Formats a member's power level for display: `owner`/`admin`/`moderator` for standard
/// levels, empty for `0` (default), and the exact integer string for custom levels.
pub fn member_role_display(role: MemberRole, power_level: i64) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    match role {
        MemberRole::Owner => Cow::Borrowed("owner"),
        MemberRole::Admin | MemberRole::Moderator | MemberRole::User => match power_level {
            100 => Cow::Borrowed("admin"),
            50 => Cow::Borrowed("moderator"),
            0 => Cow::Borrowed(""),
            _ => Cow::Owned(power_level.to_string()),
        },
    }
}

pub fn notify_label(level: NotifyLevel) -> &'static str {
    match level {
        NotifyLevel::All => "All messages",
        NotifyLevel::Mentions => "Mentions only",
        NotifyLevel::Mute => "Muted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(target: &str, via: &[&str]) -> Result<Address, String> {
        Ok(Address::Room {
            target: target.to_owned(),
            via: via.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    /// The sigil was cut off as the first byte, which panicked on an id starting with
    /// a letter of more than one byte (as from a tombstone's replacement room).
    #[test]
    fn a_room_id_starting_with_a_letter_beyond_ascii_is_refused_without_a_panic() {
        assert_eq!(checked_room_id("é!abc:example.org"), None);
        assert_eq!(checked_room("ü#room:example.org"), None);
        assert_eq!(server_of_room("€x:example.org"), None);
        assert_eq!(
            checked_room_id("!abc:example.org"),
            Some("!abc:example.org".to_owned())
        );
    }

    #[test]
    fn aliases_and_ids() {
        assert_eq!(
            parse_address("#rust:matrix.org"),
            room("#rust:matrix.org", &[])
        );
        assert_eq!(
            parse_address("  <#rust:matrix.org>\n"),
            room("#rust:matrix.org", &[])
        );
        assert_eq!(
            parse_address("!abc123:example.org"),
            room("!abc123:example.org", &[])
        );
        assert_eq!(
            parse_address("!abc123:example.org?via=example.org&via=matrix.org"),
            room("!abc123:example.org", &["example.org", "matrix.org"])
        );
        assert_eq!(
            parse_address("!abc123:example.org example.org, via=matrix.org:8448"),
            room("!abc123:example.org", &["example.org", "matrix.org:8448"])
        );
        assert_eq!(
            parse_address("@alice:example.org"),
            Ok(Address::User("@alice:example.org".to_owned()))
        );
    }

    #[test]
    fn matrix_to_links() {
        assert_eq!(
            parse_address("https://matrix.to/#/#rust:matrix.org"),
            room("#rust:matrix.org", &[])
        );
        assert_eq!(
            parse_address("https://matrix.to/#/%23rust%3Amatrix.org"),
            room("#rust:matrix.org", &[])
        );
        assert_eq!(
            parse_address("https://matrix.to/#/!abc:example.org?via=example.org&via=matrix.org"),
            room("!abc:example.org", &["example.org", "matrix.org"])
        );
        // A link to a message identifies both its room and event.
        assert_eq!(
            parse_address("https://matrix.to/#/!abc:example.org/$event?via=example.org"),
            Ok(Address::Event {
                room: "!abc:example.org".to_owned(),
                event: "$event".to_owned(),
                via: vec!["example.org".to_owned()],
            })
        );
        assert_eq!(
            parse_address("https://matrix.to/#/@bob:example.org"),
            Ok(Address::User("@bob:example.org".to_owned()))
        );
        assert!(parse_address("https://matrix.to/#/").is_err());
        assert!(parse_address("https://matrix.to/#/nonsense").is_err());
    }

    #[test]
    fn browse_recognises_room_addresses_and_links() {
        let mut form = NewPopup::new(Stage::Browse);
        let mut address = |text: &str| {
            form.dir_query.set(text);
            form.dir_address()
        };
        let found = |target: &str, via: &[&str]| {
            Some(BrowseTarget::Room {
                target: target.to_owned(),
                via: via.iter().map(|&s| s.to_owned()).collect(),
            })
        };
        assert_eq!(address("#rust:matrix.org"), found("#rust:matrix.org", &[]));
        assert_eq!(
            address("  https://matrix.to/#/%23rust%3Amatrix.org  "),
            found("#rust:matrix.org", &[])
        );
        assert_eq!(
            address("https://matrix.to/#/!abc:example.org?via=other.org"),
            found("!abc:example.org", &["other.org"])
        );
        // A link to a message: its room.
        assert_eq!(
            address("https://matrix.to/#/!abc:example.org/$event?via=example.org"),
            found("!abc:example.org", &["example.org"])
        );
        // A person, by their ID or a link to them.
        for person in ["@bob:example.org", "https://matrix.to/#/@bob:example.org"] {
            assert_eq!(
                address(person),
                Some(BrowseTarget::Person("@bob:example.org".to_owned())),
                "{person}"
            );
        }
        for words in [
            "",
            "rust",
            "#rust",
            "rust:matrix.org",
            "https://example.org",
        ] {
            assert_eq!(address(words), None, "{words}");
        }
    }

    #[test]
    fn matrix_scheme_links() {
        assert_eq!(
            parse_address("matrix:r/rust:matrix.org"),
            room("#rust:matrix.org", &[])
        );
        assert_eq!(
            parse_address("matrix:roomid/abc:example.org?via=example.org&action=join"),
            room("!abc:example.org", &["example.org"])
        );
        assert_eq!(
            parse_address("matrix:roomid/abc:example.org/e/event?via=example.org"),
            Ok(Address::Event {
                room: "!abc:example.org".to_owned(),
                event: "$event".to_owned(),
                via: vec!["example.org".to_owned()],
            })
        );
        assert_eq!(
            parse_address("matrix:u/bob:example.org?action=chat"),
            Ok(Address::User("@bob:example.org".to_owned()))
        );
        assert!(parse_address("matrix:nothing").is_err());
    }

    #[test]
    fn garbage_is_refused_with_a_sentence() {
        for input in [
            "",
            "   ",
            "rust",
            "#rust",
            "#:matrix.org extra words here!",
            "https://example.org/#/#rust:matrix.org",
            "!abc:example.org not_a_server!",
            "#rust:matrix.org\u{1b}[31m",
            "$event:example.org",
            "javascript:alert(1)",
        ] {
            let err = parse_address(input).expect_err(input);
            assert!(err.ends_with('.'), "{input:?}: {err}");
            assert!(!err.contains('\u{1b}'));
        }
    }

    #[test]
    fn user_ids() {
        assert_eq!(
            parse_user(" @bob:example.org "),
            Ok("@bob:example.org".into())
        );
        assert_eq!(parse_user("bob:example.org"), Ok("@bob:example.org".into()));
        assert_eq!(
            parse_user("https://matrix.to/#/@bob:example.org"),
            Ok("@bob:example.org".into())
        );
        for input in [
            "",
            "bob",
            "@bob",
            "@bob:",
            "@bo b:example.org",
            "#room:example.org",
            "https://matrix.to/#/#room:example.org",
        ] {
            assert!(parse_user(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn alias_local_parts() {
        assert_eq!(parse_alias_local(" #rats "), Ok("rats".into()));
        assert_eq!(parse_alias_local("rat-room_2"), Ok("rat-room_2".into()));
        for input in ["", "#", "rats:example.org", "two words", "a#b"] {
            assert!(parse_alias_local(input).is_err(), "{input:?}");
        }
    }

    fn details(members: &[(&str, bool)]) -> RoomDetails {
        RoomDetails {
            name: "Rats".into(),
            can_rename: true,
            can_set_topic: true,
            can_invite: true,
            notify: Some(NotifyLevel::All),
            members: members
                .iter()
                .map(|(name, invited)| RoomMember {
                    user_id: format!("@{name}:example.org"),
                    name: (*name).to_owned(),
                    role: MemberRole::User,
                    invited: *invited,
                    own: false,
                    removable: false,
                    ..RoomMember::default()
                })
                .collect(),
            ..RoomDetails::default()
        }
    }

    #[test]
    fn info_rows_follow_permissions_and_the_filter() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        assert_eq!(
            popup.rows(),
            [
                InfoRow::Favourite,
                InfoRow::LowPriority,
                InfoRow::Pinned,
                InfoRow::Gallery,
                InfoRow::Leave
            ]
        );
        popup.set_details(details(&[
            ("alice", false),
            ("bob", false),
            ("carol", true),
        ]));
        assert_eq!(popup.rows().len(), 11 + 3);
        popup.set_filter("BO".into());
        assert_eq!(popup.rows().len(), 11 + 1);
        assert_eq!(popup.selected_member().unwrap().name, "bob");
        // Emptying the filter keeps the member selected, wherever it is now.
        popup.set_filter(String::new());
        assert_eq!(popup.selected_member().unwrap().name, "bob");
        popup.set_filter("zzz".into());
        assert_eq!(popup.current(), Some(InfoRow::SettingsToggle));
        // The selection stays with the member when the list changes under it.
        popup.set_filter(String::new());
        popup.select(InfoRow::Member(1));
        popup.set_details(details(&[("zed", false), ("alice", false), ("bob", false)]));
        assert_eq!(popup.selected_member().unwrap().name, "bob");
        // Nothing to edit or invite to without the rights.
        let mut plain = details(&[("alice", false)]);
        plain.can_rename = false;
        plain.can_set_topic = false;
        plain.can_invite = false;
        popup.set_details(plain);
        assert_eq!(
            popup.rows(),
            [
                InfoRow::Favourite,
                InfoRow::LowPriority,
                InfoRow::Pinned,
                InfoRow::Gallery,
                InfoRow::Notify,
                InfoRow::OwnName,
                InfoRow::Leave,
                InfoRow::SettingsToggle,
                InfoRow::Member(0)
            ]
        );
        popup.step(100);
        assert_eq!(popup.current(), Some(InfoRow::Member(0)));
        popup.step(-100);
        assert_eq!(popup.current(), Some(InfoRow::Favourite));
    }

    #[test]
    fn an_invitation_can_only_be_declined() {
        let popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
        assert_eq!(popup.rows(), [InfoRow::Leave]);
        assert_eq!(popup.leave_label(), "Decline invitation");
    }

    #[test]
    fn the_name_input_stops_at_what_a_server_takes_and_the_topic_does_not() {
        let mut form = NewPopup::new(Stage::Create);
        form.name.insert(&"x".repeat(NAME_MAX + 10));
        assert_eq!(form.name.len(), NAME_MAX);
        // A character is never split: 2-byte "é" cannot take the last byte.
        let mut form = NewPopup::new(Stage::CreateSpace);
        form.name.insert(&"x".repeat(NAME_MAX - 1));
        form.name.insert("é");
        assert_eq!(form.name.len(), NAME_MAX - 1);
        form.topic.insert(&"y".repeat(FIELD_MAX + 10));
        assert_eq!(form.topic.len(), FIELD_MAX);
    }

    #[test]
    fn a_popup_opened_anew_keeps_nothing_that_was_said_of_a_person() {
        let mut popup = NewPopup::new(Stage::Invite);
        popup.past = Some(crate::matrix::PastMessages::Shareable);
        popup.user.set("@bob:example.org");
        popup.set_doubt("@bob:example.org".into(), Doubt::NoLongerVerified);
        assert!(!popup.share_offered());
        popup.go(Stage::Invite);
        assert_eq!(popup.doubt(), None);
        assert!(popup.share_offered());
        assert!(popup.share_past);
        // And whoever is in the field is asked about again.
        assert_eq!(popup.person_to_check().as_deref(), Some("@bob:example.org"));
    }

    #[test]
    fn debug_output_names_nothing_private() {
        let mut popup = NewPopup::new(Stage::Create);
        popup.name = "Secret plans".into();
        popup.user = "@bob:example.org".into();
        let text = format!("{popup:?}");
        assert!(!text.contains("Secret") && !text.contains("bob"));
        let mut info = InfoPopup::new("!r:example.org", "Secret plans", RoomKind::Room);
        info.set_details(details(&[("alice", false)]));
        let text = format!("{info:?}");
        assert!(!text.contains("Secret") && !text.contains("alice"));
    }

    #[test]
    fn links_with_empty_parts_are_refused_not_fatal() {
        // The library behind the links indexes into each part of the path; these
        // used to end the program.
        for input in [
            "https://matrix.to/#/!room:host///",
            "https://matrix.to/#///!room:host",
            "https://matrix.to/#////",
            "https://matrix.to/#//",
            "https://matrix.to/#/!room:host//$event",
            "https://matrix.to/#/!room:host/",
            "https://matrix.to/#/%",
            "https://matrix.to/#/?via=example.org",
            "matrix:r//",
            "matrix:r/",
            "matrix:roomid//e/",
            "matrix:///",
            "matrix:",
        ] {
            let _ = parse_address(input);
            let _ = parse_user(input);
        }
        // Nothing but slashes, or an empty part in the middle: not a link to anything.
        for input in [
            "https://matrix.to/#////",
            "https://matrix.to/#/!room:host//$event",
            "matrix:r//",
            "matrix:roomid//e/",
        ] {
            assert!(parse_address(input).is_err(), "{input}");
        }
        // Slashes too many around the address are only untidy.
        for input in [
            "https://matrix.to/#/!room:host/",
            "https://matrix.to/#/!room:host///",
            "https://matrix.to/#///!room:host",
        ] {
            assert_eq!(parse_address(input), room("!room:host", &[]), "{input}");
        }
    }

    #[test]
    fn no_link_can_panic() {
        // Every arrangement of the characters that matter, behind each kind of link.
        let pieces = [
            "/", "%", "?", "#", "!", "@", "$", ":", "a", "%2F", "&via=", "=", "r", "u",
        ];
        let mut tried = 0;
        for base in [
            "https://matrix.to/#/",
            "https://matrix.to/",
            "matrix:",
            "matrix:r/",
            "!",
            "#",
            "@",
        ] {
            for a in pieces {
                for b in pieces {
                    for c in pieces {
                        for d in pieces {
                            let input = format!("{base}{a}{b}{c}{d}");
                            let _ = parse_address(&input);
                            let _ = parse_user(&input);
                            tried += 1;
                        }
                    }
                }
            }
        }
        assert!(tried > 200_000);
    }

    #[test]
    fn nothing_hides_behind_percent_signs() {
        for input in [
            // Escape, newline, tab and space, encoded.
            "https://matrix.to/#/%23room%1b[31m:example.org",
            "https://matrix.to/#/%23room%0a:example.org",
            "https://matrix.to/#/%23ro%20om:example.org",
            "https://matrix.to/#/!room%09:example.org",
            "https://matrix.to/#/@bob%0a:example.org",
            "matrix:u/bob%0a:example.org",
            "matrix:r/room%1b:example.org",
            "matrix:roomid/room%20x:example.org",
            // Direction overrides and characters that cannot be seen, as they are
            // and encoded.
            "#room\u{202e}moor:example.org",
            "#room\u{200b}:example.org",
            "@bob\u{200b}:example.org",
            "@bob\u{202e}evil:example.org",
            "@bob\u{feff}:example.org",
            "https://matrix.to/#/%40bob%E2%80%8B:example.org",
            "https://matrix.to/#/%23room%E2%80%AE:example.org",
            "!room:example.org?via=exa\u{200b}mple.org",
            "https://matrix.to/#/!room:example.org?via=exa%E2%80%8Bmple.org",
        ] {
            assert!(parse_address(input).is_err(), "{input:?}");
            assert!(parse_user(input).is_err(), "{input:?}");
        }
        // The complaint itself carries nothing of the kind to the screen.
        let err = parse_address("!room:example.org exa\u{202e}mple").unwrap_err();
        assert!(!err.contains('\u{202e}'));
        assert!(parse_alias_local("ra\u{200b}ts").is_err());
        assert!(parse_alias_local("ra\u{202e}ts").is_err());
    }

    #[test]
    fn spellings_of_matrix_to() {
        for input in [
            "http://matrix.to/#/#rust:matrix.org",
            "HTTPS://MATRIX.TO/#/#rust:matrix.org",
            "Https://Matrix.To/#/%23rust:matrix.org",
        ] {
            assert_eq!(
                parse_address(input),
                room("#rust:matrix.org", &[]),
                "{input}"
            );
        }
        assert_eq!(
            parse_user("HTTP://matrix.to/#/@bob:example.org"),
            Ok("@bob:example.org".into())
        );
        // matrix.to, but not a link to anything.
        for input in [
            "https://matrix.to",
            "https://matrix.to/",
            "https://matrix.to/docs",
        ] {
            assert_eq!(parse_address(input).unwrap_err(), BAD_MATRIX_TO, "{input}");
        }
    }

    #[test]
    fn empty_and_malformed_parts() {
        for input in [
            "#:matrix.org",
            "#room:",
            "@:example.org",
            "@bob:",
            "!",
            "!:example.org",
            "!r:host#extra",
            "!r:host/extra",
            "!r:not_a_host!",
            "matrix:r/:example.org",
            "matrix:u/:example.org",
            "matrix://evil.example:999/r/rust:matrix.org",
            "matrix:r/rust:matrix.org#frag",
            "MATRIX://x/r/rust:matrix.org",
        ] {
            assert!(parse_address(input).is_err(), "{input:?}");
        }
        assert!(parse_user(":example.org").is_err());
        assert!(parse_user("@:example.org").is_err());
        // Rooms of the newest version have ids without a server part.
        assert_eq!(
            parse_address("!9xcIvO0s67btxlOiSEwIkDmmmso1C8694gNflknIm1k"),
            room("!9xcIvO0s67btxlOiSEwIkDmmmso1C8694gNflknIm1k", &[])
        );
        // The scheme in capitals is still the scheme.
        assert_eq!(
            parse_address("MATRIX:r/rust:matrix.org"),
            room("#rust:matrix.org", &[])
        );
        // Too long to be anything.
        assert!(parse_address(&format!("#{}:example.org", "a".repeat(300))).is_err());
        assert!(parse_address(&"#".repeat(5000)).is_err());
        assert!(parse_user(&format!("@{}:example.org", "a".repeat(300))).is_err());
    }

    #[test]
    fn servers_to_ask_once_each_and_not_too_many() {
        // Repeats do not crowd out the others, wherever they come from.
        assert_eq!(
            parse_address("!r:a.org a.org a.org, a.org b.org"),
            room("!r:a.org", &["a.org", "b.org"])
        );
        assert_eq!(
            parse_address("!r:a.org?via=a.org&via=a.org&via=b.org a.org c.org"),
            room("!r:a.org", &["a.org", "c.org", "b.org"])
        );
        assert_eq!(
            parse_address("https://matrix.to/#/!r:a.org?via=a.org&via=b.org&via=a.org b.org"),
            room("!r:a.org", &["b.org", "a.org"])
        );
        let many: Vec<String> = (0..40).map(|n| format!("s{n}.org")).collect();
        let Ok(Address::Room { via, .. }) = parse_address(&format!("!r:a.org {}", many.join(" ")))
        else {
            panic!("not a room");
        };
        assert_eq!(via.len(), VIA_MAX);
        assert_eq!(via[0], "s0.org");
        // A comma belongs to the list, not to the address before it.
        assert_eq!(
            parse_address("#rust:matrix.org, matrix.org"),
            room("#rust:matrix.org", &["matrix.org"])
        );
    }

    #[test]
    fn user_ids_in_brackets() {
        assert_eq!(
            parse_user("<@bob:example.org>"),
            Ok("@bob:example.org".into())
        );
        assert_eq!(
            parse_address("<@bob:example.org>"),
            Ok(Address::User("@bob:example.org".into()))
        );
    }

    #[test]
    fn what_is_typed_into_a_field_is_text() {
        assert_eq!(
            clean_input("a\u{1b}[31mb\u{202e}c\td\ne\u{7}"),
            "a[31mbc    d e"
        );
        // Names may hold characters that join others into one picture.
        assert_eq!(
            clean_input("👨\u{200d}👩\u{200d}👧"),
            "👨\u{200d}👩\u{200d}👧"
        );
    }

    fn child(id: &str) -> SpaceChild {
        SpaceChild {
            room_id: id.to_owned(),
            name: id.trim_start_matches('!').to_owned(),
            joined: true,
            ..SpaceChild::default()
        }
    }

    fn space_details(children: &[&str], can_edit: bool) -> RoomDetails {
        RoomDetails {
            space: Some(crate::matrix::SpaceDetails {
                children: children.iter().map(|id| child(id)).collect(),
                more: false,
                can_edit,
            }),
            ..details(&[("alice", false)])
        }
    }

    #[test]
    fn a_space_keeps_the_selection_on_its_room_and_drops_questions_that_no_longer_apply() {
        let mut popup = InfoPopup::for_space("!s:example.org", "Space");
        assert_eq!(popup.leave_label(), "Leave space");
        popup.set_details(space_details(&["!a", "!b"], true));
        popup.select(InfoRow::Child(1));
        let question = Confirm::RemoveChild("!b".into());
        assert!(popup.question_stands(&question));
        // A room added in front: the selection and the question stay with "!b".
        popup.set_details(space_details(&["!new", "!a", "!b"], true));
        assert_eq!(popup.selected_child().unwrap().room_id, "!b");
        assert!(popup.question_stands(&question));
        // The right is gone: so is the question.
        popup.set_details(space_details(&["!new", "!a", "!b"], false));
        assert!(!popup.question_stands(&question));
        popup.set_details(space_details(&["!new", "!a", "!b"], true));
        assert!(popup.question_stands(&question));
        // Not known (any more), it goes by the defaults, and is as good as none.
        let mut pending = space_details(&["!new", "!a", "!b"], true);
        pending.permissions_pending = true;
        popup.set_details(pending);
        assert!(!popup.question_stands(&question));
        popup.set_details(space_details(&["!new", "!a"], true));
        assert!(!popup.question_stands(&question));

        // A room's info: the question about its space goes when the space does.
        let mut room = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let work = SpaceRef {
            id: "!work:example.org".into(),
            name: "Work".into(),
            can_edit: true,
        };
        room.set_space_context(Some(work.clone()), true);
        room.select(InfoRow::RemoveFromSpace);
        let question = Confirm::RemoveFromSpace(work.id.clone());
        room.set_space_context(Some(work.clone()), false);
        assert!(room.question_stands(&question));
        assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
        // Another space is not the one it was asked about.
        let other = SpaceRef {
            id: "!other:example.org".into(),
            ..work.clone()
        };
        room.set_space_context(Some(other), false);
        assert!(!room.question_stands(&question));
        assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
        // Nor while we may no longer change the space.
        let read_only = SpaceRef {
            can_edit: false,
            ..work
        };
        room.set_space_context(Some(read_only), false);
        assert!(!room.question_stands(&question));
        assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
        room.set_space_context(None, false);
        assert!(!room.question_stands(&question));
        // Its row is gone, and none is highlighted: not Leave, which has come to its place.
        assert_eq!(room.current(), None);
        assert!(
            !format!(
                "{:?}",
                SpaceRef {
                    id: "!secret:example.org".into(),
                    name: "Secret".into(),
                    can_edit: true
                }
            )
            .contains("ecret")
        );
    }

    #[test]
    fn a_private_space_has_no_slot_for_encryption() {
        let mut form = NewPopup::new(Stage::CreateSpace);
        form.focus = NewPopup::ACCESS;
        form.step(1);
        assert_eq!(form.focus, NewPopup::BUTTON);
        form.step(-1);
        assert_eq!(form.focus, NewPopup::ACCESS);
        assert!(!form.flip(NewPopup::EXTRA));
        assert!(form.flip(NewPopup::ACCESS));
        form.step(1);
        assert_eq!(form.focus, NewPopup::EXTRA);
        assert!(form.field_mut().is_some());
    }

    #[test]
    fn form_state() {
        let mut form = NewPopup::new(Stage::Choose);
        assert!(!form.single && form.field_mut().is_none());
        assert_eq!(Stage::CHOICES[form.choice], Stage::Browse);
        form.step(-1);
        assert_eq!(form.choice, Stage::CHOICES.len() - 1);
        assert_eq!(Stage::CHOICES[form.choice], Stage::CreateSpace);
        form.step(-1);
        assert_eq!(form.choice, 2);
        form.go(Stage::CHOICES[form.choice]);
        assert_eq!(form.stage, Stage::Create);
        // Name, topic, a switch, the encryption switch, the button.
        form.field_mut().unwrap().insert("n");
        form.step(2);
        assert!(form.field_mut().is_none() && form.flip(NewPopup::ACCESS));
        assert!(form.public);
        form.step(1);
        form.field_mut().unwrap().insert("a");
        assert_eq!((form.name.as_str(), form.alias.as_str()), ("n", "a"));
        assert!(!form.flip(NewPopup::EXTRA) && form.encrypted);
        form.flip(NewPopup::ACCESS);
        assert!(form.field_mut().is_none() && form.flip(NewPopup::EXTRA) && !form.encrypted);
        form.step(1);
        form.step(1);
        assert_eq!(form.focus, NewPopup::NAME);
        // Going elsewhere drops the complaint, not what was typed.
        form.error = Some("no".into());
        form.go(Stage::Browse);
        assert!(form.error.is_none());
        form.go(Stage::Create);
        assert_eq!(form.name, "n");
    }

    #[test]
    fn questions_and_edits_end_when_their_reason_does() {
        let mut list = details(&[("alice", false), ("bob", false)]);
        list.members[1].removable = true;
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        popup.set_details(list.clone());
        popup.select(InfoRow::Member(1));
        // The member is still there and still removable: the question stands.
        let remove = Confirm::Remove("@bob:example.org".into());
        popup.set_details(list.clone());
        assert!(popup.question_stands(&remove));
        // No longer removable, or gone.
        let mut demoted = list.clone();
        demoted.members[1].removable = false;
        popup.set_details(demoted);
        assert!(!popup.question_stands(&remove));
        let chat = Confirm::NewChat("@bob:example.org".into());
        assert!(popup.question_stands(&chat));
        // (Of somebody else it is not, and those who are not banned cannot be let in again.)
        popup.select(InfoRow::Member(0));
        assert!(!popup.question_stands(&chat));
        popup.select(InfoRow::Member(1));
        let unban = Confirm::Unban("@bob:example.org".into());
        assert!(!popup.question_stands(&unban));
        let mut banned = list.clone();
        banned.members[1].unbannable = true;
        popup.set_details(banned);
        assert!(popup.question_stands(&unban) && popup.question_stands(&chat));
        popup.set_details(details(&[("alice", false)]));
        assert!(!popup.question_stands(&chat));
        // It is about the row that is selected, and only while nothing is under way.
        popup.select(InfoRow::Leave);
        assert!(popup.question_stands(&Confirm::Leave));
        popup.wait_for(Pending::Leave, "Leaving…");
        assert!(!popup.question_stands(&Confirm::Leave));
        assert!(popup.answered(Pending::Leave));
        popup.select(InfoRow::Favourite);
        assert!(!popup.question_stands(&Confirm::Leave));
        // An edit we lost the right to make is over, and says why.
        popup.on_top = OnTop::Field(InfoRow::Topic, "new".into());
        let mut plain = details(&[("alice", false)]);
        plain.can_set_topic = false;
        popup.set_details(plain);
        assert!(popup.on_top.field().is_none() && popup.error.is_some());
    }

    /// The one that is highlighted, if it is on our own server and we may change them.
    #[test]
    fn a_question_about_an_address_is_about_one_that_can_be_deleted() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let mut list = details(&[("alice", true)]);
        list.canonical_alias = Some("#main:elsewhere.org".into());
        list.local_aliases = vec!["#rats:example.org".into(), "#mice:example.org".into()];
        list.settings_power.can_aliases = true;
        popup.set_details(list.clone());
        let entries = address_entries(&list);
        for (at, entry) in entries.iter().enumerate() {
            popup.on_top = OnTop::Page(SettingSubview::Addresses {
                input: LineEdit::new(),
                focus: 1,
                selected: at,
                error: None,
                notice: None,
            });
            for other in &entries {
                let may = other.alias == entry.alias && entry.is_local;
                assert_eq!(popup.may_delete(&other.alias), may);
            }
            popup.busy = Some("Saving…");
            assert!(!popup.may_delete(&entry.alias));
            popup.busy = None;
            popup.details.as_mut().unwrap().settings_power.can_aliases = false;
            assert!(!popup.may_delete(&entry.alias));
            popup.set_details(list.clone());
        }
        assert_eq!(entries.iter().filter(|entry| entry.is_local).count(), 2);
        popup.on_top = OnTop::Nothing;
        assert!(!popup.may_delete("#rats:example.org"));
    }

    #[test]
    fn an_accepted_invitation_becomes_a_room() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
        popup.set_kind(RoomKind::Favourite);
        assert_eq!(
            popup.rows(),
            [
                InfoRow::Favourite,
                InfoRow::LowPriority,
                InfoRow::Pinned,
                InfoRow::Gallery,
                InfoRow::Leave
            ]
        );
        assert_eq!(popup.leave_label(), "Leave room");
    }

    #[test]
    fn up_from_the_first_row_scrolls_to_the_top() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        popup.set_details(details(&[("alice", false)]));
        popup.scroll = 5;
        popup.step(-1);
        assert_eq!((popup.selected, popup.scroll), (0, 4));
        popup.step(-10);
        assert_eq!(popup.scroll, 0);
        assert!(!popup.reveal);
        popup.step(1);
        assert!(popup.selected == 1 && popup.reveal);
    }

    #[test]
    fn only_the_awaited_answer_ends_the_wait() {
        use crate::matrix::Change;
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        popup.wait_for(Pending::Step(2), "Removing…");
        assert!(!popup.answered(Pending::Change(Change::Name)));
        assert!(!popup.answered(Pending::Step(1)));
        assert!(!popup.answered(Pending::Chat(1)));
        assert!(popup.busy.is_some());
        assert!(popup.answered(Pending::Step(2)));
        assert!(popup.busy.is_none() && popup.pending.is_none());
        assert!(!popup.answered(Pending::Step(2)));
    }

    #[test]
    fn debug_output_of_addresses_and_questions() {
        let text = format!(
            "{:?} {:?} {:?} {:?} {:?} {:?}",
            parse_address("#secret:example.org").unwrap(),
            parse_address("@bob:example.org").unwrap(),
            Confirm::Remove("@bob:example.org".into()),
            Confirm::NewChat("@bob:example.org".into()),
            BrowseTarget::Room {
                target: "#secret:example.org".into(),
                via: vec!["hidden.example".into()],
            },
            BrowseTarget::Person("@bob:example.org".into()),
        );
        assert!(
            !text.contains("secret") && !text.contains("bob") && !text.contains("hidden"),
            "{text}"
        );
        assert!(text.contains("BrowseTarget::Room(via 1 servers)"), "{text}");
        assert_eq!(
            confirm_keys("Enter again, Esc to stay · and more"),
            "Enter again, Esc to stay"
        );
        assert_eq!(confirm_keys("no more"), "no more");
    }

    #[test]
    fn role_display_and_moderation_prompts_cover_custom_levels_guard_and_redacted_debug() {
        assert_eq!(member_role_display(MemberRole::Owner, i64::MAX), "owner");
        assert_eq!(member_role_display(MemberRole::Admin, 100), "admin");
        assert_eq!(member_role_display(MemberRole::Moderator, 50), "moderator");
        assert_eq!(member_role_display(MemberRole::User, 0), "");
        assert_eq!(member_role_display(MemberRole::Moderator, 75), "75");
        assert_eq!(member_role_display(MemberRole::User, -5), "-5");

        let custom_mod = RoomMember {
            user_id: "@alice:example.org".into(),
            name: "Alice".into(),
            role: MemberRole::Moderator,
            power_level: 75,
            own: true,
            role_editable: true,
            ..RoomMember::default()
        };
        let mut chooser = RoleChooser::new(
            &Person::from_member(&custom_mod, true),
            Own {
                creator: false,
                level: 80,
                admins: 1,
            },
        );
        assert_eq!(
            chooser.options,
            [(75, "Custom"), (50, "Moderator"), (0, "Default")]
        );
        assert_eq!(chooser.chosen(), Some((75, "Custom")));
        assert!(!chooser.needs_last_admin_confirm(50));
        assert!(chooser.select(2));
        assert_eq!(chooser.chosen(), Some((0, "Default")));

        let sole_admin = RoomMember {
            user_id: "@alice:example.org".into(),
            name: "Alice".into(),
            role: MemberRole::Admin,
            power_level: 100,
            own: true,
            role_editable: true,
            ..RoomMember::default()
        };
        let self_admin_chooser = RoleChooser::new(
            &Person::from_member(&sole_admin, true),
            Own {
                creator: false,
                level: 100,
                admins: 1,
            },
        );
        assert!(self_admin_chooser.needs_last_admin_confirm(50));
        assert!(!self_admin_chooser.needs_last_admin_confirm(100));

        let other = RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            role: MemberRole::Admin,
            power_level: 100,
            own: false,
            role_editable: true,
            ..RoomMember::default()
        };
        let chooser_other = RoleChooser::new(
            &Person::from_member(&other, true),
            Own {
                creator: true,
                level: 100,
                admins: 1,
            },
        );
        assert!(!chooser_other.needs_last_admin_confirm(50));

        let mut ban = BanPrompt::new("@bob:example.org".into(), "Bob Secret".into());
        ban.reason.set("spamming links");
        let debug = format!(
            "{:?} {:?} {:?}",
            ban,
            chooser_other,
            Confirm::Unban("@bob:example.org".into())
        );
        for secret in ["bob", "Bob", "Secret", "spamming", "alice"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }

    #[test]
    fn knock_requests_rows_selection_and_permission_guards() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let alice = RoomKnockRequest {
            user_id: "@alice:example.org".into(),
            name: "Alice".into(),
            reason: Some("secret reason".into()),
            acceptable: true,
            declinable: true,
            bannable: true,
        };
        let bob = RoomKnockRequest {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            reason: None,
            acceptable: true,
            declinable: true,
            bannable: true,
        };
        let mut d = details(&[("mod", false)]);
        d.knock_requests = vec![alice.clone(), bob.clone()];
        popup.set_details(d);

        // Knock requests appear above Members and remain visible when filtering members.
        popup.set_filter("zzz".to_owned());
        let rows = popup.rows();
        assert!(rows.contains(&InfoRow::KnockRequest(0)));
        assert!(rows.contains(&InfoRow::KnockRequest(1)));
        assert!(!rows.iter().any(|r| matches!(r, InfoRow::Member(_))));

        // Select Bob (index 1); removing Alice shifts Bob to index 0, keeping Bob selected.
        popup.select(InfoRow::KnockRequest(1));
        assert_eq!(
            popup.selected_knock_request().map(|k| k.user_id.as_str()),
            Some("@bob:example.org")
        );
        let question = Confirm::DeclineKnock("@bob:example.org".into());
        assert!(popup.question_stands(&question));
        popup.on_top = OnTop::Reason(BanPrompt::for_knock(
            "@bob:example.org".into(),
            "Bob".into(),
        ));
        let dbg = format!("{:?} {:?}", question, popup.on_top.reason().unwrap());
        assert!(!dbg.contains("bob") && !dbg.contains("Bob"), "{dbg}");

        let mut d2 = details(&[("mod", false)]);
        let mut bob_no_ban = bob;
        bob_no_ban.declinable = false;
        bob_no_ban.bannable = false;
        d2.knock_requests = vec![bob_no_ban];
        popup.set_details(d2);
        assert_eq!(popup.current(), Some(InfoRow::KnockRequest(0)));
        assert!(!popup.question_stands(&question));
        assert!(popup.on_top.reason().is_none());
        assert!(
            popup
                .error
                .as_deref()
                .is_some_and(|e| e.contains("no longer allowed to ban"))
        );
    }

    #[test]
    fn address_entries_normalize_and_permissions_validation() {
        let mut d = details(&[("admin", false)]);
        d.canonical_alias = Some("#main:example.org".into());
        d.alt_aliases = vec!["#alt:example.org".into(), "#main:example.org".into()];
        d.local_aliases = vec!["#main:example.org".into(), "#local-only:example.org".into()];
        let entries = address_entries(&d);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].alias, "#main:example.org");
        assert!(entries[0].is_canonical && entries[0].is_alt && entries[0].is_local);
        assert_eq!(entries[1].alias, "#alt:example.org");
        assert!(!entries[1].is_canonical && entries[1].is_alt && !entries[1].is_local);
        assert_eq!(entries[2].alias, "#local-only:example.org");
        assert!(!entries[2].is_canonical && !entries[2].is_alt && entries[2].is_local);

        assert_eq!(
            normalize_alias_input("chat", Some("example.org")).as_deref(),
            Ok("#chat:example.org")
        );
        assert_eq!(
            normalize_alias_input(" #other:matrix.org ", Some("example.org")).as_deref(),
            Ok("#other:matrix.org")
        );
        assert!(normalize_alias_input("chat", None).is_err());
        assert!(normalize_alias_input("   ", Some("example.org")).is_err());
        assert!(normalize_alias_input("bad alias", Some("example.org")).is_err());

        // Permissions draft validation: non-creator level cap & self-lockout guard.
        let mut perm_details = details(&[("mod", false)]);
        perm_details.own_power_level = 50;
        perm_details.settings_power.can_permissions = true;
        perm_details.permissions = RoomPermissions {
            change_settings: 50,
            power_levels_event_level: 50,
            explicit_power_levels_rule: false,
            ..RoomPermissions::default()
        };
        let mut too_high = PermissionsEdit::of(perm_details.permissions);
        too_high.next.ban = 100;
        assert!(validate_permissions_draft(&perm_details, &too_high).is_err());

        // Without permission, validation refuses.
        perm_details.settings_power.can_permissions = false;
        let unchanged = PermissionsEdit::of(perm_details.permissions);
        assert!(validate_permissions_draft(&perm_details, &unchanged).is_err());

        // Self-lockout when raising `change_settings` above own level even with lower PL cap check.
        perm_details.settings_power.can_permissions = true;
        perm_details.own_power_level = 75;
        let mut ok_mod = PermissionsEdit::of(perm_details.permissions);
        ok_mod.next.ban = 50;
        assert!(validate_permissions_draft(&perm_details, &ok_mod).is_ok());

        // Another admin lowered one while the window was open: it was not raised here.
        let mut left_alone = PermissionsEdit::of(RoomPermissions {
            ban: 100,
            change_settings: 100,
            ..perm_details.permissions
        });
        left_alone.next.invite = 50;
        assert_eq!(
            validate_permissions_draft(&perm_details, &left_alone),
            Ok(())
        );

        // Creator bypasses numeric limits.
        perm_details.own_is_creator = true;
        perm_details.own_power_level = i64::MAX;
        assert!(validate_permissions_draft(&perm_details, &too_high).is_ok());
    }

    #[test]
    fn upgrading_is_greyed_without_the_power_in_a_bridged_room_and_once_replaced() {
        use crate::matrix::RoomSettingsPower;

        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        // Nothing known yet: nothing to do.
        assert_eq!(popup.upgrade_refused(), None);
        assert!(!popup.setting_editable(RoomSetting::Upgrade));
        let mut d = details(&[("admin", false)]);
        d.settings_power = RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        };
        popup.set_details(d.clone());
        assert_eq!(popup.upgrade_refused(), None);
        assert!(popup.setting_editable(RoomSetting::Upgrade));
        assert!(popup.settings().contains(&RoomSetting::Upgrade));
        // Bridged: the words the plan gives.
        popup.bridged = true;
        assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
        assert_eq!(BRIDGED_NO_UPGRADE, "A bridged room can't be upgraded here.");
        assert!(!popup.setting_editable(RoomSetting::Upgrade));
        popup.bridged = false;
        // Without the power to close the room.
        let mut weak = d.clone();
        weak.settings_power.can_upgrade = false;
        popup.set_details(weak);
        assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
        assert!(!popup.setting_editable(RoomSetting::Upgrade));
        // Without the power, bridged or not, the power is the reason.
        popup.bridged = true;
        assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
        popup.bridged = false;
        // The permissions not arrived yet (just joined): that is the reason, not the
        // rights, whatever the defaults meanwhile say; and an open confirmation goes.
        let mut pending = d.clone();
        pending.settings_power.can_upgrade = false;
        pending.permissions_pending = true;
        popup.set_details(pending.clone());
        assert_eq!(popup.upgrade_refused(), Some(PERMISSIONS_NOT_YET));
        assert!(!popup.setting_editable(RoomSetting::Upgrade));
        popup.set_details(d.clone());
        popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
            focus: 2,
            error: None,
            scroll: 0,
        });
        popup.set_details(pending);
        assert!(popup.on_top.page().is_none());
        assert_eq!(popup.error.as_deref(), Some(PERMISSIONS_NOT_YET));
        popup.error = None;
        popup.set_details(d.clone());
        assert_eq!(popup.upgrade_refused(), None);
        // Replaced already.
        let mut done = d.clone();
        done.tombstoned = true;
        popup.set_details(done);
        assert_eq!(popup.upgrade_refused(), Some(UPGRADED_ALREADY));
        assert!(!popup.setting_editable(RoomSetting::Upgrade));
        // A space is not upgraded from here: its rooms would stay with the old one.
        let mut space = InfoPopup::for_space("!s:example.org", "Space");
        space.set_details(d);
        assert!(!space.settings().contains(&RoomSetting::Upgrade));
        assert!(!space.setting_editable(RoomSetting::Upgrade));
    }

    #[test]
    fn the_upgrade_confirmation_goes_with_the_power_but_waits_for_its_own_answer() {
        use crate::matrix::RoomSettingsPower;

        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let mut d = details(&[("admin", false)]);
        d.settings_power = RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        };
        popup.set_details(d.clone());
        popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
            focus: 2,
            error: None,
            scroll: 0,
        });
        let mut weak = d.clone();
        weak.settings_power.can_upgrade = false;
        popup.set_details(weak);
        assert!(popup.on_top.page().is_none());
        assert!(
            popup
                .error
                .as_deref()
                .is_some_and(|e| e.contains("upgrade"))
        );
        // Under way: the tombstone the upgrade itself makes does not withdraw it.
        popup.error = None;
        popup.set_details(d.clone());
        popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
            focus: 1,
            error: None,
            scroll: 0,
        });
        popup.wait_for(Pending::Upgrade(7), "Upgrading the room…");
        let mut done = d.clone();
        done.tombstoned = true;
        popup.set_details(done.clone());
        assert!(popup.on_top.page().is_some());
        // Not under way (upgraded elsewhere): withdrawn, and said why.
        assert!(popup.answered(Pending::Upgrade(7)));
        popup.set_details(done);
        assert!(popup.on_top.page().is_none());
        assert_eq!(popup.notice.as_deref(), Some(UPGRADED_ALREADY));
    }

    #[test]
    fn bridges_found_while_the_upgrade_is_confirmed_withdraw_it() {
        use crate::matrix::RoomSettingsPower;

        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let mut d = details(&[("admin", false)]);
        d.settings_power = RoomSettingsPower {
            can_upgrade: true,
            ..RoomSettingsPower::default()
        };
        popup.set_details(d);
        let confirm = || {
            OnTop::Page(SettingSubview::UpgradeConfirm {
                focus: 2,
                error: None,
                scroll: 0,
            })
        };
        // None found: it stays.
        popup.on_top = confirm();
        popup.set_bridged(false);
        assert!(popup.on_top.page().is_some());
        assert_eq!(popup.error, None);
        // Found: withdrawn, with the reason the row gives too.
        popup.set_bridged(true);
        assert!(popup.on_top.page().is_none());
        assert_eq!(popup.error.as_deref(), Some(BRIDGED_NO_UPGRADE));
        assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
        // Under way already: its answer is waited for.
        popup.error = None;
        popup.set_bridged(false);
        popup.on_top = confirm();
        popup.wait_for(Pending::Upgrade(3), "Upgrading the room…");
        popup.set_bridged(true);
        assert!(popup.on_top.page().is_some());
        assert_eq!(popup.error, None);
    }

    #[test]
    fn room_settings_rows_debug_redaction_and_permission_withdrawal() {
        use crate::matrix::{RoomJoinRule, RoomSettingsPower};

        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        let mut d = details(&[("admin", false)]);
        d.encrypted = Some(false);
        d.join_rule = Some(RoomJoinRule::Invite);
        d.settings_power = RoomSettingsPower {
            can_join_rule: true,
            can_history: true,
            can_guests: true,
            can_encrypt: true,
            can_avatar: true,
            can_aliases: true,
            can_permissions: true,
            can_upgrade: true,
        };
        d.local_aliases = vec!["#secret-alias:example.org".into()];
        popup.set_details(d.clone());

        let collapsed = popup.rows();
        let st_idx = collapsed
            .iter()
            .position(|r| *r == InfoRow::SettingsToggle)
            .unwrap();
        let mem_idx = collapsed
            .iter()
            .position(|r| *r == InfoRow::Member(0))
            .unwrap();
        assert_eq!(st_idx + 1, mem_idx);
        assert!(!collapsed.iter().any(|r| matches!(r, InfoRow::Setting(_))));

        popup.settings_open = true;
        let expanded = popup.rows();
        let exp_st = expanded
            .iter()
            .position(|r| *r == InfoRow::SettingsToggle)
            .unwrap();
        for (i, s) in RoomSetting::ALL.iter().enumerate() {
            assert_eq!(expanded[exp_st + 1 + i], InfoRow::Setting(*s));
        }
        assert_eq!(
            expanded[exp_st + 1 + RoomSetting::ALL.len()],
            InfoRow::Member(0)
        );

        assert!(popup.setting_editable(RoomSetting::JoinRule));
        assert!(popup.setting_editable(RoomSetting::Encryption));
        assert!(popup.setting_editable(RoomSetting::Direct));

        // A rule that lets the members of a space in can be changed, as the plain ones.
        for rule in RoomJoinRule::EDITABLE {
            let mut other = d.clone();
            other.join_rule = Some(rule);
            popup.set_details(other);
            assert!(popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
        }
        // A private or custom one is not, even if the power permits state events.
        for rule in [RoomJoinRule::Private, RoomJoinRule::Custom] {
            let mut other = d.clone();
            other.join_rule = Some(rule);
            other.encrypted = Some(true);
            popup.set_details(other);
            assert!(!popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
            assert!(!popup.setting_editable(RoomSetting::Encryption));
            assert!(popup.setting_editable(RoomSetting::Direct));
        }

        // Debug redaction across all SettingSubview variants.
        let views = [
            SettingSubview::JoinRule { selected: 0 },
            SettingSubview::JoinSpaces {
                rule: RoomJoinRule::Restricted,
                rows: vec![SpaceChoice {
                    id: "!secret-space:example.org".into(),
                    name: Some("SECRET_SPACE".into()),
                    on: true,
                    was: false,
                }],
                selected: 0,
                focus: 0,
                error: Some("SECRET_ERR".into()),
            },
            SettingSubview::GuestAccess { selected: 0 },
            SettingSubview::ListConfirm {
                focus: 1,
                scroll: 0,
            },
            SettingSubview::History { selected: 1 },
            SettingSubview::EncryptConfirm {
                confirm: LineEdit::with_text("SECRET_CONFIRM"),
                focus: 0,
                error: Some("SECRET_ERR".into()),
            },
            SettingSubview::Picture {
                path: LineEdit::with_text("/tmp/secret-pic.png"),
                focus: 0,
                error: Some("SECRET_ERR".into()),
                notice: Some("SECRET_NOTE".into()),
                picked: Some(crate::files::Source::Bytes {
                    name: "secret-picked.png".into(),
                    mime: "image/png".into(),
                    data: b"SECRET_BYTES".to_vec().into(),
                    video: None,
                    small: None,
                }),
            },
            SettingSubview::Addresses {
                input: LineEdit::with_text("#secret-typed:example.org"),
                focus: 0,
                selected: 0,
                error: Some("SECRET_ERR".into()),
                notice: Some("SECRET_NOTE".into()),
            },
            SettingSubview::Permissions {
                draft: PermissionsEdit::default(),
                selected: 0,
                error: Some("SECRET_ERR".into()),
            },
            SettingSubview::UpgradeConfirm {
                focus: 1,
                error: Some("SECRET_ERR".into()),
                scroll: 0,
            },
        ];
        let dbg = format!("{views:?}");
        for secret in [
            "SECRET_CONFIRM",
            "SECRET_ERR",
            "SECRET_NOTE",
            "secret-pic",
            "SECRET_BYTES",
            "secret-typed",
            "secret-space",
            "SECRET_SPACE",
        ] {
            assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
        }

        // Permission loss withdraws active editing subviews in set_details.
        popup.set_details(d.clone());
        popup.on_top = OnTop::Page(SettingSubview::Picture {
            path: LineEdit::new(),
            focus: 0,
            error: None,
            notice: None,
            picked: None,
        });
        let mut revoked = d.clone();
        revoked.settings_power.can_avatar = false;
        popup.set_details(revoked);
        assert!(popup.on_top.page().is_none());
        assert!(popup.error.is_some());

        // Encryption becoming true withdraws EncryptConfirm with notice.
        popup.set_details(d.clone());
        popup.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
            confirm: LineEdit::new(),
            focus: 0,
            error: None,
        });
        let mut now_enc = d;
        now_enc.encrypted = Some(true);
        popup.set_details(now_enc);
        assert!(popup.on_top.page().is_none());
        assert!(popup.notice.is_some());
    }

    #[test]
    fn info_rows_are_cached_until_inputs_change() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        popup.set_details(details(&[
            ("Alice", false),
            ("Bob", false),
            ("Übung", false),
        ]));
        let base_builds = popup.rows_build_count();

        // Repeated reads and navigation within unchanged state must not recompute rows.
        let first = popup.rows();
        let _ = popup.current();
        let _ = popup.selected_member();
        let _ = popup.typing_blind();
        popup.step(1);
        popup.step(-1);
        let second = popup.rows();
        assert_eq!(first, second);
        assert_eq!(popup.rows_build_count(), base_builds);

        // Changing the filter recomputes once and matches Unicode case-insensitively.
        popup.set_filter("üb".into());
        assert_eq!(popup.rows_build_count(), base_builds + 1);
        assert_eq!(popup.selected_member().unwrap().name, "Übung");
        assert_eq!(popup.rows_build_count(), base_builds + 1);

        // Direct field mutation on settings_open invalidates the cache on next read.
        popup.settings_open = true;
        assert!(
            popup
                .rows()
                .iter()
                .any(|row| matches!(row, InfoRow::Setting(_)))
        );
        assert_eq!(popup.rows_build_count(), base_builds + 2);
        let _ = popup.rows();
        assert_eq!(popup.rows_build_count(), base_builds + 2);

        // Updating space context rebuilds once.
        popup.set_space_context(
            Some(SpaceRef {
                id: "!s:example.org".into(),
                name: "Space".into(),
                can_edit: true,
            }),
            true,
        );
        assert!(popup.rows().contains(&InfoRow::AddToSpace));
        assert!(popup.rows().contains(&InfoRow::RemoveFromSpace));
        assert_eq!(popup.rows_build_count(), base_builds + 3);

        // Replacing details with the same member count still invalidates via details_rev.
        popup.set_filter(String::new());
        let before_details = popup.rows_build_count();
        popup.set_details(details(&[("Zoe", false), ("Yara", false), ("Xan", false)]));
        assert_eq!(popup.rows_build_count(), before_details + 1);

        // Switching kind to pending invalidates and drops joined-only action rows.
        popup.set_kind(RoomKind::Invite);
        assert_eq!(
            popup.rows(),
            [
                InfoRow::Leave,
                InfoRow::Member(0),
                InfoRow::Member(1),
                InfoRow::Member(2),
            ]
        );
        assert_eq!(popup.rows_build_count(), before_details + 2);
    }

    fn allowed(id: &str, name: Option<&str>) -> crate::matrix::AllowedSpace {
        crate::matrix::AllowedSpace {
            id: id.to_owned(),
            name: name.map(str::to_owned),
        }
    }

    #[test]
    fn an_answer_counts_only_for_the_request_waited_for() {
        let mut asked = Asked::<bool>::default();
        assert!(asked.value().is_none());
        // Never asked.
        asked.answer(1, Ok(true));
        assert!(asked.value().is_none());
        asked.ask(2);
        asked.ask(3);
        asked.answer(2, Ok(true));
        assert!(asked.value().is_none());
        asked.answer(3, Ok(false));
        assert_eq!(asked.known(), Some(&false));
        // Asked again, what is known stays until the answer; a failure does not.
        asked.ask(4);
        assert_eq!(asked.known(), Some(&false));
        asked.answer(4, Err("no".into()));
        assert_eq!(asked.known(), None);
        assert!(asked.value().is_some());
        asked.ask(5);
        assert!(asked.value().is_none());
        // A change of ours is newer than an answer still on its way.
        asked.set(Ok(true));
        asked.answer(5, Ok(false));
        assert_eq!(asked.known(), Some(&true));
        // The connection goes: what is known stays, what is waited for does not come.
        asked.ask(6);
        asked.give_up();
        assert_eq!(asked.known(), Some(&true));
        let mut asked = Asked::<bool>::default();
        asked.give_up();
        assert!(asked.value().is_none());
        asked.ask(7);
        asked.give_up();
        assert!(matches!(asked.value(), Some(Err(_))));
    }

    #[test]
    fn the_spaces_to_choose_from_are_the_rooms_own_first_and_follow_it() {
        let mut allow = RoomAllow {
            spaces: vec![allowed("!a", None), allowed("!b", Some("Old name"))],
            ..RoomAllow::default()
        };
        let mut rows = space_choices(
            &allow,
            [
                ("!c".to_owned(), "C".to_owned()),
                ("!b".to_owned(), "B".to_owned()),
                ("!d".to_owned(), "D".to_owned()),
            ],
        );
        let shown = |rows: &[SpaceChoice]| -> Vec<(String, Option<String>, bool, bool)> {
            rows.iter()
                .map(|row| (row.id.clone(), row.name.clone(), row.on, row.was))
                .collect()
        };
        let row = |id: &str, name: Option<&str>, on, was| {
            (id.to_owned(), name.map(str::to_owned), on, was)
        };
        assert_eq!(
            shown(&rows),
            [
                row("!a", None, true, true),
                row("!b", Some("B"), true, true),
                row("!c", Some("C"), false, false),
                row("!d", Some("D"), false, false),
            ]
        );
        // The user takes out B and lets C in; someone else takes out A and B, and lets
        // D and one more in. No row moves, and what the user did stays.
        rows[1].on = false;
        rows[2].on = true;
        allow.spaces = vec![allowed("!d", None), allowed("!e", None)];
        follow_allow(&mut rows, &allow);
        assert_eq!(
            shown(&rows),
            [
                row("!a", None, false, false),
                row("!b", Some("B"), false, false),
                row("!c", Some("C"), true, false),
                row("!d", Some("D"), true, true),
                row("!e", None, true, true),
            ]
        );
        // The user gets into E: its name is known from now on. D is called as the room list
        // calls it, whatever the room says.
        allow.spaces = vec![allowed("!d", Some("Other")), allowed("!e", Some("E"))];
        follow_allow(&mut rows, &allow);
        assert_eq!(
            shown(&rows)[3..],
            [
                row("!d", Some("D"), true, true),
                row("!e", Some("E"), true, true),
            ]
        );
    }

    /// The versions the reasons name are the ones ruma's own rules for them begin with.
    #[test]
    fn the_versions_named_for_the_rules_of_spaces_are_the_ones_that_have_them() {
        use matrix_sdk::ruma::RoomVersionId as Version;

        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        assert_eq!(popup.join_rule_refused(RoomJoinRule::Restricted), None);
        for (version, knock, restricted, knock_restricted) in [
            (Version::V1, false, false, false),
            (Version::V6, false, false, false),
            (Version::V7, true, false, false),
            (Version::V8, true, true, false),
            (Version::V9, true, true, false),
            (Version::V10, true, true, true),
            (Version::V11, true, true, true),
            (Version::V12, true, true, true),
        ] {
            let mut d = details(&[]);
            d.join_rule = Some(RoomJoinRule::Invite);
            d.known_rules = crate::matrix::KnownRules::of(&version);
            assert!(d.known_rules.is_some(), "{version}");
            popup.set_details(d);
            let refused = |rule| popup.join_rule_refused(rule);
            assert_eq!(
                refused(RoomJoinRule::Restricted),
                (!restricted).then_some("needs room version 8 or newer"),
                "{version}"
            );
            assert_eq!(
                refused(RoomJoinRule::KnockRestricted),
                (!knock_restricted).then_some("needs room version 10 or newer"),
                "{version}"
            );
            assert_eq!(
                refused(RoomJoinRule::Knock),
                (!knock).then_some("needs room version 7 or newer"),
                "{version}"
            );
            for rule in [RoomJoinRule::Invite, RoomJoinRule::Public] {
                assert_eq!(refused(rule), None, "{version}");
            }
        }
        // The rule a room has already was possible, whatever its version is said to know;
        // and of a version not known here, knocking is left to the server.
        let mut d = details(&[]);
        d.join_rule = Some(RoomJoinRule::Knock);
        d.known_rules = crate::matrix::KnownRules::of(&Version::V1);
        popup.set_details(d.clone());
        assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
        d.join_rule = Some(RoomJoinRule::Invite);
        d.known_rules = None;
        popup.set_details(d);
        assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
    }

    #[test]
    fn a_locked_list_of_spaces_locks_the_rule_that_uses_it_and_no_other() {
        let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
        for lock in [AllowLock::TooLong, AllowLock::Unreadable] {
            for rule in RoomJoinRule::EDITABLE {
                let mut d = details(&[]);
                d.settings_power.can_join_rule = true;
                d.join_rule = Some(rule);
                d.allow.locked = Some(lock);
                popup.set_details(d.clone());
                assert_eq!(
                    popup.setting_editable(RoomSetting::JoinRule),
                    !rule.through_spaces(),
                    "{lock:?} {rule:?}"
                );
                assert_eq!(
                    popup.join_rule_locked(),
                    rule.through_spaces().then(|| lock.reason())
                );
                assert!(popup.join_rule_refused(RoomJoinRule::Restricted).is_some());
                assert_eq!(popup.join_rule_refused(RoomJoinRule::Public), None);
                d.allow.locked = None;
                popup.set_details(d);
                assert!(popup.setting_editable(RoomSetting::JoinRule));
            }
        }
    }
}
