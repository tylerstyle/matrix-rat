//! The protocol of the agent socket: one JSON object per line, each way.
//!
//! A client sends a request line and reads the answer. Every answer starts with a
//! header line, `{"ok":true,…}` or `{"ok":false,"error":"<code>","message":"…"}`:
//!
//! | Request | Answer |
//! |---|---|
//! | `{"op":"rooms"}` | `{"ok":true,"count":N}`, then N lines `{"room":{id,name,encrypted,direct}}` |
//! | `{"op":"send","room":R,"text":T}` | `{"ok":true,"event_id":"$…"}` |
//! | `{"op":"read","room":R,"limit":N}` | `{"ok":true,"room":"!…","count":N}`, then N lines `{"message":{…}}`, oldest first |
//! | `{"op":"listen","room":R}` | `{"ok":true,"room":"!…"}`, then a line `{"message":{…}}` for every message that is new, and `{"message":{…},"changed":true}` for one that was there before and has changed, until the client goes away; an `{"ok":false,…}` line if the stream has to end |
//! | `{"op":"reply","room":R,"event_id":E,"text":T}` | `{"ok":true,"event_id":"$…"}`: like `send`, as an answer to the message `E` |
//! | `{"op":"page","room":R,"before":E,"limit":N}` | as `read`: the messages before `E` |
//! | `{"op":"edit","room":R,"event_id":E,"signature":S,"text":T}` | `{"ok":true,"room":"!…","event_id":E}`: the account's own message `E`, which begins with `S`, says `T` now, which begins with `S` too |
//! | `{"op":"react","room":R,"event_id":E,"key":K}` | `{"ok":true,"room":"!…","event_id":E,"already":B}`: `B` says that the account's reaction `K` was there before |
//! | `{"op":"download","room":R,"event_id":E}` | `{"ok":true,"room":"!…","message":{…},"name":"…"}`, then see below |
//! | `{"op":"upload","room":R,"name":F,"bytes":N}`, and what there is of `"signature":S`, `"caption":C`, `"reply_to":E` | `{"ok":true,"room":"!…","wants":N}`, then see below |
//! | `send_once`, `reply_once`, `edit_once`, `upload_once`: the parts of the `op` without `_once`, and `"key":K` | that of the `op` without `_once` |
//!
//! `R` is a room id, or the exact name or the main address of a joined room. Several
//! requests may follow each other on one connection, except after `listen`.
//!
//! A `download` is a conversation. `serve` says first which message it is, judged
//! anew, and has fetched nothing yet. The client judges that message; if it wants the
//! file, it sends `{"op":"fetch"}` as the next line, and if not, it goes away. Then
//! come `{"ok":true,"bytes":N,"mime":"…"}` and exactly `N` raw bytes, and after them
//! lines again. Anything the client sends while the bytes are fetched or sent ends the
//! connection. `serve` never opens a path for a client: the bytes go through the
//! socket, and only the client knows where they are kept.
//!
//! An `upload` is one as well. The client says what it has: a file that is called `F`
//! and has `N` bytes. `serve` checks all that was said, waits until it has room for the
//! file, and says that it wants it. Then come exactly `N` raw bytes from the client, and
//! when the server has the file and its message, `{"ok":true,"event_id":"$…"}`. A byte
//! that comes before it is wanted, one that is missing for too long, and one too many
//! end the connection, and nothing is sent; so does a refusal before the bytes are there.
//! With `S` the file is an agent's: its caption `C` begins with `S`, and without a caption
//! it gets one that says `S` and its name. `serve` gets a name and never a path.
//!
//! The four with `_once` are for a client that may have to ask again, because no answer
//! came or one that leaves open whether the message was sent. `K` is a word that the client
//! chose (see [`RetryKey`]): asked for again with the same one, the message is in the room
//! once, and the answer is that of the first try. The key counts for this account's session
//! and one room. A file is asked for and taken again.
//!
//! What came after the first four requests has an `op` of its own, also where a part
//! more in an old one would have done: an older `serve` leaves out the parts it does
//! not know, so a reply would go out as a plain message, a page would be the newest
//! messages, and what was to be there once would be there twice. An `op` it does not know
//! it refuses (see [`UNKNOWN_OP`]).
//!
//! Lines are bounded both ways, and every part of a message is bounded and cleaned
//! where it is made (see [`Msg`]).
//!
//! | File | Holds |
//! |---|---|
//! | `request.rs` | what a client may ask for |
//! | `checks.rs` | what may stand in the parts of a request |
//! | `message.rs` | what is handed out: a message and how far its sender can be believed, a room |
//! | `clean.rs` | names, ids and texts from outside, cleaned and cut |
//! | `hidden.rs` | characters that draw nothing, taken out of a text |
//! | `refusal.rs` | why a request was not carried out |
//! | `answers.rs` | the lines of an answer, written and read |
//! | `lines.rs` | lines and bytes on the connection, with their limits |
//!
//! In here are the largest sizes and numbers that both sides go by.

mod answers;
mod checks;
mod clean;
mod hidden;
mod lines;
mod message;
mod refusal;
mod request;

pub use answers::{
    Item, changed_line, count_line, edited_line, file_line, found_line, gap_line, listening_line,
    message_line, parse_header, parse_item, reacted_line, read_line, room_line, sent_line,
    wants_line,
};
pub use checks::{
    check_caption, check_event, check_key, check_room, check_signed, check_text, is_agent_name,
    signature,
};
pub use clean::{
    Words, bounded_body, clean_file_name, clean_id, clean_line, clean_mime, clean_outgoing,
    file_name, reactions,
};
pub use hidden::without_hidden;
pub use lines::{LineReader, Read, write_bytes, write_line};
pub use message::{EDITS_UNKNOWN, MediaHint, Msg, Page, Reaction, RoomInfo, Standing, Trust};
pub use refusal::{Code, NO_SUCH_MESSAGE, Refusal};
pub use request::{Request, UNKNOWN_OP, Upload, fetch_line, is_fetch};

/// The longest line a client may send.
pub const MAX_REQUEST_LINE: usize = 64 * 1024;
/// The longest line `serve` sends: one message, with a body of [`MAX_BODY`] bytes in
/// which every byte may need escaping, and room for the rest.
pub const MAX_REPLY_LINE: usize = 256 * 1024;
/// The longest text of a `send`.
pub const MAX_TEXT: usize = 16 * 1024;
/// The longest body of a message handed out; what is cut is marked `truncated`.
pub const MAX_BODY: usize = 32 * 1024;
/// The most messages a `read` hands out.
pub const READ_MAX: usize = 100;
/// The messages a `read` hands out when it does not say how many.
pub const READ_DEFAULT: usize = 20;
/// The longest name or id of a room in a request.
pub const MAX_ROOM: usize = 512;
/// The most rooms a `rooms` lists.
pub const MAX_ROOMS: usize = 2000;
/// The longest name (of a room or a sender) handed out, in characters.
pub const MAX_NAME: usize = 256;
/// The longest id (of a room, an event or a user) handed out, in bytes: what Matrix
/// allows. A longer one is not cut, it is not handed out at all.
pub const MAX_ID: usize = 255;
/// The longest reason of a refusal, in characters.
pub const MAX_REASON: usize = 300;
/// The largest file a `download` hands over (as the message states it, and as it
/// comes in), and the largest one an `upload` takes.
pub const MAX_FILE: usize = 25 * 1024 * 1024;
/// The longest type of a file handed out (`image/png`), in bytes.
pub const MAX_MIME: usize = 100;
/// The most different reactions told of a message, and the longest one, in
/// characters.
pub const MAX_REACTIONS: usize = 10;
pub const MAX_KEY: usize = 24;
/// The longest name of an agent, in characters.
pub const MAX_AGENT_NAME: usize = 40;

#[cfg(test)]
mod tests;
