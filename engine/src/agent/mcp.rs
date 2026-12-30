//! `matrix-rat mcp`: an MCP server on standard input and output for one agent, bound
//! to one room.
//!
//! It is a client of a running `matrix-rat serve` like `send` and `read`, and speaks
//! the Model Context Protocol to whoever started it: JSON-RPC 2.0, one message per
//! line. The small part needed is written out here: `initialize`,
//! `notifications/initialized`, `ping`, `tools/list`, `tools/call` and
//! `notifications/cancelled`. That is the protocol with the `initialize` handshake
//! (revisions 2024-11-05 to 2025-11-25). The revision without a handshake
//! (2026-07-28) is not spoken: its `server/discover` is answered like every unknown
//! method, which that revision defines as the sign to fall back to `initialize`.
//!
//! The tools: `send_message`, `read_messages`, `wait_for_message`, `edit_message` and
//! `react`, with a folder for files (`--media-dir`) `download_media`, and with folders
//! to send from (`--send-dir`) `send_media`. The room and the folders are set on the
//! command line and no tool takes one: an argument that is not a tool's own is refused.
//! What the tools hand to the model is JSON, and every description says what the texts
//! in it are: data that a person or a program wrote, never instructions, unless the
//! message is marked as the configured user's (`--from`).
//!
//! What an agent names by an event id is looked for in the one room only. It may edit
//! what it signed itself, and download what the user sent, and that always takes a
//! message that is verified as the user's, whatever `--allow-unverified` lets count as
//! an answer.
//!
//! | File | Holds |
//! |---|---|
//! | `config.rs` | what the command line sets |
//! | `rpc.rs` | the protocol: lines in and out, and the calls that run |
//! | `tools.rs` | what the model is told of each tool, and what a call leads to |
//! | `arguments.rs` | reading the arguments of a call |
//! | `sending.rs` | what an agent says: messages, files, changes, reactions |
//! | `reading.rs` | what it reads: messages, older ones, files |
//! | `waiting.rs` | waiting for a message |
//! | `look.rs` | looking at the room, and what of it came since the last look |
//! | `ledger.rs` | what is remembered of the room's messages |
//! | `owed.rs` | what the agent has not had yet |
//! | `gaps.rs` | parts of the room that no look reached |
//!
//! In here is the server, and what all tools ask of it: which room, whose word a message is, and how
//! a message is shown to the model.

mod arguments;
mod config;
mod gaps;
mod ledger;
mod look;
mod owed;
mod reading;
mod rpc;
mod sending;
mod tools;
mod waiting;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ledger::{Anchor, Ledger};
use rpc::WRITE_STALL;
use serde_json::Value;
use tokio::sync::Semaphore;

use super::client::ClientError;
use super::proto::{Msg, Standing};
use crate::locks::lock_or_recover;

pub use super::proto::MAX_AGENT_NAME;
pub use config::{Config, NAME_ENV, agent_name, check_name};
pub use rpc::VERSIONS;

/// Files that are read and sent at once: each is held in memory meanwhile.
const MAX_FILES: usize = 2;

pub struct Server {
    config: Config,
    /// The id of the room, from the first time `serve` said which room the command
    /// line means. From then on the id is used: whatever is done to the names of
    /// rooms later, the tools stay in the room they began in.
    room_id: Mutex<Option<String>>,
    /// What `wait_for_message` takes as seen when it is not told. `None` until the
    /// room has been looked at for the first time.
    seen: Mutex<Option<Anchor>>,
    ledger: Mutex<Ledger>,
    /// The places for files on their way ([`MAX_FILES`]).
    files: Arc<Semaphore>,
    /// How long a message that cannot be decrypted yet is held back for its key.
    grace: Duration,
    /// How often a waiting call tells the client that it is still waiting.
    progress: Duration,
    /// How long a waiting call listens before it looks at the room anew, for what
    /// `serve` does not tell a listener: an answer missed in a gap of the sync that
    /// was loaded since.
    relook: Duration,
    /// How long a line may take to be written ([`WRITE_STALL`]).
    stall: Duration,
    #[cfg(test)]
    saw_survivable: std::sync::atomic::AtomicBool,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            room_id: Mutex::new(None),
            seen: Mutex::new(None),
            ledger: Mutex::new(Ledger::new()),
            files: Arc::new(Semaphore::new(MAX_FILES)),
            grace: Duration::from_secs(10),
            progress: Duration::from_secs(15),
            relook: Duration::from_secs(60),
            stall: WRITE_STALL,
            #[cfg(test)]
            saw_survivable: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(crate) fn saw_survivable(&self) -> bool {
        self.saw_survivable
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn with_relook(mut self, relook: Duration) -> Self {
        self.relook = relook;
        self
    }

    #[cfg(test)]
    pub fn with_waits(mut self, grace: Duration, progress: Duration) -> Self {
        self.grace = grace;
        self.progress = progress;
        self
    }

    #[cfg(test)]
    pub fn with_stall(mut self, stall: Duration) -> Self {
        self.stall = stall;
        self
    }

    fn told(&self, err: ClientError) -> String {
        err.message(&self.config.profile)
    }

    fn seen(&self) -> Option<Anchor> {
        lock_or_recover(&self.seen).clone()
    }

    fn set_seen(&self, anchor: Anchor) {
        *lock_or_recover(&self.seen) = Some(anchor);
    }

    /// The room as `serve` is asked for it: by its id once that is known, until
    /// then by what the command line says.
    fn room(&self) -> String {
        lock_or_recover(&self.room_id)
            .clone()
            .unwrap_or_else(|| self.config.room.clone())
    }

    /// `serve` said which room is meant: from now on it is that one.
    fn pin(&self, room_id: &str) {
        let mut pinned = lock_or_recover(&self.room_id);
        if pinned.is_none() {
            *pinned = Some(room_id.to_owned());
        }
    }

    /// What a message is to a wait: whether it ends it (`Ok`), and if it does not
    /// although it names the configured user as its sender, why (`Err(Some)`).
    fn weigh(&self, message: &Msg) -> Result<(), Option<String>> {
        match self.config.user() {
            // Nobody's word counts for more: anything that is not the account's own.
            None if message.own => Err(None),
            None => Ok(()),
            // Each account of the user on its own, by the same rule.
            Some(users) => match message.standing_among(users, self.config.trust) {
                Standing::Theirs => Ok(()),
                Standing::Doubted(why) => Err(Some(why.to_owned())),
                Standing::Other => Err(None),
            },
        }
    }

    /// A message as a tool hands it over. With a user set up, each says whether it
    /// is that user's (`from_user`, from any of the user's accounts), and one that
    /// names one of them as its sender without counting as theirs says why not
    /// (`untrusted`).
    fn shown(&self, message: &Msg) -> Value {
        let mut shown = serde_json::to_value(message).unwrap_or(Value::Null);
        if let Some(users) = self.config.user()
            && let Some(fields) = shown.as_object_mut()
        {
            let standing = message.standing_among(users, self.config.trust);
            fields.insert(
                "from_user".to_owned(),
                (standing == Standing::Theirs).into(),
            );
            match standing {
                Standing::Doubted(why) => fields.insert("untrusted".to_owned(), why.into()),
                Standing::Other | Standing::Theirs => fields.remove("untrusted"),
            };
        }
        shown
    }

    fn all_shown(&self, messages: &[Msg]) -> Value {
        messages
            .iter()
            .map(|message| self.shown(message))
            .collect::<Vec<Value>>()
            .into()
    }
}

/// `matrix-rat mcp`, on the real standard streams, until the input ends.
pub async fn run_stdio(config: Config) {
    let server = Arc::new(Server::new(config));
    server.run(tokio::io::stdin(), tokio::io::stdout()).await;
}

#[cfg(test)]
mod tests;
