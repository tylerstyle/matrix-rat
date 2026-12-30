//! The programs of the user's that the app starts: the player of voice messages, the
//! recorder and its encoder, what transcribes and translates, the summary command,
//! ffmpeg, the clipboard's tools and what raises the window.
//!
//! However different they are, the same holds for each of them, and it is written here:
//!
//! - [`find`]: a command line from a setting becomes a program and its arguments. It is
//!   looked up, and nothing is run for that.
//! - [`group`]: a program is started without a shell, in a process group of its own. It
//!   is killed with all it started, always waited for, and never outlives the app.
//! - [`holds`]: it stops with the app (Ctrl-Z) and goes on with it, and that while does
//!   not count against its time.
//! - [`run()`]: most of them are given something, write an answer and end. That is one
//!   function: feeding, reading within a limit, waiting, and leaving nothing behind.
//!
//! The player ([`crate::audio`]), the recorder ([`crate::audio::record`]) and the
//! conversion of a video ([`crate::transcode`]) follow their programs while they work,
//! each in its own way: they use the first three and not the last.
//!
//! Two programs are started elsewhere, on purpose. The editor (`crate::editor`) has the
//! terminal, its keys and its Ctrl-Z, in the app's own process group. What opens a link
//! (`shell::terminal`) is the user's: it is not killed when the app ends.

mod find;
mod group;
mod holds;
mod run;
#[cfg(test)]
pub(crate) mod testing;

pub(crate) use find::{BadCommand, command_line, expand_home, find_on_path};
pub(crate) use group::Group;
#[cfg(test)]
pub(crate) use group::in_a_group_of_its_own;
pub(crate) use holds::{Holds, Limit, PROGRAMS, Stall, hold_programs};
pub(crate) use run::{Program, Ran, run};
