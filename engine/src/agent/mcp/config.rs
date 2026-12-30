//! What the command line sets for one agent: its name, its room, whose word counts, and the
//! folders for files. No tool can change any of it.

use std::path::PathBuf;
use std::sync::Arc;

use crate::agent::keep::Folder;
use crate::agent::proto::{self, MAX_AGENT_NAME, Trust};
use crate::agent::take::Folders;

/// What the command line set. Nothing a tool is given can change it.
#[derive(Clone)]
pub struct Config {
    /// The socket of the profile's `serve`.
    pub socket: PathBuf,
    /// For the hint when no `serve` runs.
    pub profile: String,
    /// The one room: an id, a name or an address.
    pub room: String,
    /// What the agent's messages are signed with.
    pub name: String,
    /// The accounts of the user whose messages count as answers: one person, one or
    /// more accounts (`--from`, given once for each). None: no user.
    pub from: Vec<String>,
    /// What it takes for a message to count as that user's, on each account alike.
    pub trust: Trust,
    /// Where the user's files are saved (`--media-dir`). None: no file is downloaded,
    /// and the agent is not told of the tool.
    pub media: Option<Arc<Folder>>,
    /// Where the files are that the agent may send (`--send-dir`, given once for each
    /// folder). None: no file is sent, and the agent is not told of the tool.
    pub send: Option<Arc<Folders>>,
}

impl Config {
    /// The accounts of the user, if one is set up.
    pub(super) fn user(&self) -> Option<&[String]> {
        (!self.from.is_empty()).then_some(self.from.as_slice())
    }
}

/// Hand-written: the room, the user's accounts and the socket's folder are private;
/// how many accounts there are is not.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("from", &self.from.len())
            .field("trust", &self.trust)
            .field("media", &self.media.is_some())
            .field("send", &self.send)
            .finish_non_exhaustive()
    }
}

/// The variable the agent's name is read from when `--name` is not given.
pub const NAME_ENV: &str = "MATRIX_RAT_AGENT_NAME";

/// Checks a `--name` argument: something short on one line that cannot be taken for
/// the end of the signature, and of which every character can be seen.
pub fn check_name(name: &str) -> Result<String, String> {
    check_name_from(name, "--name")
}

/// The one check of an agent's name, wherever it came from (`whence`, for the
/// message).
fn check_name_from(name: &str, whence: &str) -> Result<String, String> {
    let name = name.trim();
    if proto::is_agent_name(name) {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "{whence} needs a short name: at most {MAX_AGENT_NAME} characters on one line, \
             no brackets, quotes, backticks or backslashes, no control or invisible \
             characters"
        ))
    }
}

/// The agent's name: `--name` when it is given, else the environment's ([`NAME_ENV`],
/// so that agents sharing one command line sign with their own names). Both go
/// through the same check. A variable that is set and not a fine name is an error
/// and never the same as none: nothing is guessed in its place.
pub fn agent_name(arg: Option<&str>, env: Option<&std::ffi::OsStr>) -> Result<String, String> {
    match (arg, env) {
        (Some(name), _) => check_name(name),
        // What is not Unicode fails the check like an empty name.
        (None, Some(name)) => check_name_from(name.to_str().unwrap_or(""), NAME_ENV),
        (None, None) => Err(format!(
            "mcp needs the agent's name: give --name or set {NAME_ENV}"
        )),
    }
}

#[cfg(test)]
mod tests;
