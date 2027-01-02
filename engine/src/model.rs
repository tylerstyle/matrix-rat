//! What the app shows of Matrix, in plain types of our own: messages, rooms, and what belongs to
//! them.
//!
//! The worker (`crate::matrix`) makes the messages out of what the Matrix library gives it and
//! sends them to the app. The app (`crate::app`) keeps them in its rooms, and `crate::ui` draws
//! them. So neither has to know the library. Two of its types are in here all the same: the address
//! of a file with its key (`MediaSource`), and whom a message mentions (`Mentions`).
//!
//! From outside every type is `crate::model::…`, whichever file it is in:
//!
//! | File | Holds |
//! |---|---|
//! | `message.rs` | [`Message`]: its fields, what is shown of its state, what can be done with it |
//! | `room.rs` | [`Room`] with its messages, its place in the room list and what is unread in it |
//! | `power.rs` | [`RoomPower`]: what the user may do in a room |
//! | `attachment.rs` | the file, sound or picture of a message, and where it is fetched |
//! | `poll.rs` | a poll with its answers and votes |
//! | `thread.rs` | the line under a message that began a thread, and a thread in the list of them |
//! | `pinned.rs` | a message in the list of pinned ones |
//! | `readers.rs` | who has read up to a message |
//! | `deletion.rs` | who deleted a message, and why |
//! | `undecrypted.rs` | why a message cannot be read, and what would help |
//! | `shield.rs` | the doubt about who really sent a message |
//! | `changes.rs` | which changes of ours to a message still wait to be sent, and what is tried again by itself |
//! | `times.rs` | when something was, in the words of the chat |
//! | `names.rs` | people of the same name told apart, and names cut to fit |
//! | `demo.rs` | the rooms of the demo |
//!
//! Nothing of what people write, and not who they are, may get into a log: a type that holds such a
//! thing has a `Debug` written by hand, and a new field is not in it by itself.

mod attachment;
mod changes;
mod deletion;
mod demo;
mod message;
mod names;
mod pinned;
mod poll;
mod power;
mod readers;
mod room;
mod shield;
mod thread;
mod times;
mod undecrypted;

pub use attachment::{Attachment, AudioMeta, ImageInfo, ImageSource, MediaKind, MediaRef};
pub use changes::{ChangesWaiting, TriedAgain};
pub use deletion::{DeletedBy, Deletion};
#[cfg(any(test, feature = "fuzzing"))]
pub use demo::DEMO_IMAGE;
pub use demo::{DEMO_ANIMATION, DEMO_LARGE_ANIMATION, DEMO_LONG_ANIMATION, demo_rooms};
pub use message::{
    FailedChange, ItemRef, LocalUpload, Message, MsgKind, OWN_NAME, Reaction, SendState,
};
pub use names::{Namesakes, disambiguated, fit_name, mark_namesakes, mark_namesakes_among};
pub use pinned::PinnedMessage;
pub use poll::{PollAnswer, PollInfo};
pub use power::RoomPower;
pub use readers::{ReadBy, Reader};
pub use room::{Room, RoomKind, SpaceUnread};
pub use shield::Shield;
pub use thread::{ThreadInfo, ThreadSummary};
pub(crate) use times::time_and_day;
pub use undecrypted::UtdWhy;
