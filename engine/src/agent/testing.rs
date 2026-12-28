//! For the tests of the agent channel: a folder of their own, and a `serve` whose
//! worker is the test itself (a pair of channels in place of the SDK).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::proto::{MediaHint, Msg, Page, Reaction};
use super::serve::{Limits, Served};
use crate::matrix::{
    AGENT_WATCH_TAIL, AgentCmd, AgentEvent, FileToSend, Found, HeldFile, MatrixCmd, MatrixEvent,
    MatrixHandle, RoomCategory, RoomSummary,
};

/// A fresh folder for one test, removed at its end. Its path is short: a socket's
/// address has to fit into about a hundred bytes.
pub struct Dir(PathBuf);

impl Dir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "mr-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Waits that let a test fail fast.
pub fn quick() -> Limits {
    Limits {
        idle: Duration::from_secs(20),
        line: Duration::from_secs(5),
        write: Duration::from_secs(5),
        answer: Duration::from_secs(10),
        ready: Duration::from_secs(10),
        sync: Duration::from_secs(10),
        transfer: Duration::from_secs(10),
        upload: Duration::from_secs(10),
        stop: Duration::from_millis(50),
        grace: Duration::from_secs(2),
        backlog: 64,
        connections: 32,
    }
}

/// A joined room as the worker tells it.
pub fn room(id: &str, name: &str) -> RoomSummary {
    RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// A text message of someone else, verified as theirs (see [`doubted`] for one that
/// is not).
pub fn message(event_id: &str, sender: &str, body: &str) -> Msg {
    Msg {
        event_id: event_id.to_owned(),
        sender: sender.to_owned(),
        sender_name: sender
            .trim_start_matches('@')
            .split(':')
            .next()
            .unwrap_or_default()
            .to_owned(),
        timestamp_ms: 1_700_000_000_000,
        kind: "text".to_owned(),
        body: body.to_owned(),
        edited: false,
        own: false,
        truncated: false,
        hidden_characters: false,
        warning: None,
        verified: true,
        untrusted: None,
        reply_to: None,
        media: None,
        reactions: Vec::new(),
    }
}

/// A message that names `sender` and is not verified as theirs: `warning` is what
/// the app would show about it (the lenient judgement), `why` the strict one.
pub fn doubted(event_id: &str, sender: &str, body: &str, warning: Option<&str>, why: &str) -> Msg {
    Msg {
        warning: warning.map(str::to_owned),
        verified: false,
        untrusted: Some(why.to_owned()),
        ..message(event_id, sender, body)
    }
}

/// A message that could not be decrypted (yet).
pub fn locked(event_id: &str, sender: &str) -> Msg {
    Msg {
        kind: "undecryptable".to_owned(),
        ..doubted(event_id, sender, "Unable to decrypt", None, "undecryptable")
    }
}

/// A picture that `sender` sent, verified as theirs.
pub fn picture(event_id: &str, sender: &str) -> Msg {
    Msg {
        kind: "image".to_owned(),
        media: Some(MediaHint {
            kind: "image".to_owned(),
            bytes: Some(3),
            mime: Some("image/png".to_owned()),
        }),
        ..message(event_id, sender, "photo.png")
    }
}

/// A message of the account itself.
pub fn own(event_id: &str, body: &str) -> Msg {
    Msg {
        own: true,
        ..message(event_id, BOT, body)
    }
}

/// The account `serve` runs as.
pub const BOT: &str = "@bot:example.org";
/// The person the agents ask.
pub const ANN: &str = "@ann:example.org";
/// Another account of the same person, on another server.
pub const ANN_TOO: &str = "@ann:beeper.example";
/// Someone else in the room.
pub const EVE: &str = "@eve:example.org";
/// The room the tests talk in, and its name.
pub const ROOM: &str = "!agents:example.org";
pub const ROOM_NAME: &str = "Agents";

/// A running `serve` on a socket in a folder of its own, with the test in the
/// worker's place: it sees what `serve` asks for and says what the worker would.
pub struct Fake {
    pub served: Option<Served>,
    pub commands: UnboundedReceiver<MatrixCmd>,
    pub events: crate::matrix::MatrixEventTx,
    pub socket: PathBuf,
    _dir: Dir,
}

impl Fake {
    /// Starts `serve` on a session that is logged in; nothing else is known yet.
    pub async fn start(name: &str, limits: Limits) -> Self {
        let dir = Dir::new(name);
        let socket = dir.path().join("run").join("t.sock");
        let (matrix, commands) = MatrixHandle::for_test();
        let (events, received) = crate::matrix::matrix_event_channel();
        events
            .send(MatrixEvent::LoggedIn {
                user_id: BOT.to_owned(),
            })
            .unwrap();
        let served = Served::begin(matrix, received, &socket, limits)
            .await
            .expect("serve starts");
        Self {
            served: Some(served),
            commands,
            events,
            socket,
            _dir: dir,
        }
    }

    /// Like [`Fake::start`], with the one room known and the first sync through.
    pub async fn ready(name: &str, limits: Limits) -> Self {
        let fake = Self::start(name, limits).await;
        fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
        fake.tell(MatrixEvent::CaughtUp);
        fake
    }

    /// The worker says something.
    pub fn tell(&self, event: MatrixEvent) {
        self.events.send(event).expect("serve is running");
    }

    /// The worker tells the newest messages of the room.
    pub fn watched(&self, messages: Vec<Msg>) {
        self.tell(MatrixEvent::Agent(AgentEvent::Watched {
            room_id: ROOM.to_owned(),
            messages,
        }));
    }

    /// The next thing `serve` asks of the worker. It may ask for nothing but what the
    /// agent channel is: anything else fails the test.
    pub async fn asked(&mut self) -> AgentCmd {
        let command = tokio::time::timeout(Duration::from_secs(10), self.commands.recv())
            .await
            .expect("serve asks the worker in time")
            .expect("serve is running");
        match command {
            MatrixCmd::Agent(command) => command,
            other => panic!(
                "serve asked the worker for something that is not its business: {}",
                other.describe()
            ),
        }
    }

    /// Whether `serve` has asked the worker for anything that was not looked at yet.
    pub fn asked_nothing(&mut self) -> bool {
        self.commands.try_recv().is_err()
    }

    /// Stops `serve` the way a signal does.
    pub async fn stop(&mut self) {
        if let Some(served) = self.served.take() {
            served.stop().await;
        }
    }
}

/// Another room the account is in, which nothing may ever be sent to or read from.
pub const OTHER_ROOM: &str = "!other:example.org";
pub const OTHER_ROOM_NAME: &str = "Other";

/// A file that went into the room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentFile {
    pub name: String,
    pub bytes: Vec<u8>,
    pub signature: Option<String>,
    pub caption: Option<String>,
    pub reply_to: Option<String>,
}

#[derive(Default)]
struct State {
    /// The messages of [`ROOM`], oldest first.
    messages: Vec<Msg>,
    watched: bool,
    /// The texts that were sent, as they went out.
    sent: Vec<String>,
    /// The rooms the worker was asked about.
    rooms: Vec<String>,
    /// The retry key of everything that was to be sent, in order; `None`: it had none.
    keys: Vec<Option<String>>,
    /// How many reads were answered, and how many pages before a message.
    reads: usize,
    pages: usize,
    /// No page before a message is to be had.
    pages_fail: bool,
    /// The messages that were looked up one by one, and whether that fails or gets no
    /// answer.
    finds: Vec<String>,
    finds_fail: bool,
    finds_hang: bool,
    /// Messages that a page shows as they were: their edit stands further on in the room.
    unedited: HashMap<String, Msg>,
    /// Messages that a read does not show yet: the sync has not brought them.
    unsynced: HashSet<String>,
    /// Before the message of this id stand so many pages of events that are no messages.
    quiet: HashMap<String, usize>,
    /// A read shows nothing: the room's messages cannot be loaded.
    blank: bool,
    /// What the worker was asked that is not the agent channel's business.
    odd: Vec<String>,
    /// By the id of its message: what the sender calls a file, and its bytes.
    files: HashMap<String, (String, Vec<u8>)>,
    /// The messages whose files were fetched.
    fetched: Vec<String>,
    /// A file that is asked for is not told until this is over; those that wait.
    slow: bool,
    fetching: Vec<(u64, String)>,
    /// The files that were sent, and those that wait while files are slow.
    sent_files: Vec<SentFile>,
    sending: Vec<(u64, Box<FileToSend>)>,
    /// The requests that nobody waited for any more.
    given_up: Vec<u64>,
    /// The texts sent as answers, each with the message it answers.
    replies: Vec<(String, String)>,
    /// The messages that were changed, with the signature the caller named.
    edits: Vec<(String, String, String)>,
    /// The reactions of the account.
    reactions: Vec<(String, String)>,
}

/// A `serve` whose worker is played by a task: one room with messages that can be
/// read, watched, sent to, answered, changed and reacted to, and with files, as the
/// real one would answer. For tests of what is built on the socket.
pub struct World {
    pub fake: Fake,
    state: Arc<Mutex<State>>,
    player: tokio::task::JoinHandle<()>,
}

impl World {
    /// Two rooms are known ([`ROOM`] and [`OTHER_ROOM`]), the first sync is through,
    /// and [`ROOM`] holds `messages`.
    pub async fn start(name: &str, messages: Vec<Msg>) -> Self {
        Self::start_with(name, messages, quick()).await
    }

    pub async fn start_with(name: &str, messages: Vec<Msg>, limits: Limits) -> Self {
        let mut fake = Fake::start(name, limits).await;
        fake.tell(MatrixEvent::Rooms(vec![
            room(ROOM, ROOM_NAME),
            room(OTHER_ROOM, OTHER_ROOM_NAME),
        ]));
        fake.tell(MatrixEvent::CaughtUp);
        let state = Arc::new(Mutex::new(State {
            messages,
            ..State::default()
        }));
        let commands = std::mem::replace(&mut fake.commands, unbounded_channel().1);
        let player = tokio::spawn(play(commands, fake.events.clone(), state.clone()));
        Self {
            fake,
            state,
            player,
        }
    }

    pub fn socket(&self) -> PathBuf {
        self.fake.socket.clone()
    }

    /// Someone writes in the room.
    pub fn post(&self, message: Msg) {
        let mut state = self.state.lock().unwrap();
        state.messages.push(message);
        tell_watched(&state, &self.fake.events);
    }

    /// So much is written while the sync was away that it comes in one piece: of that
    /// the worker tells a watch the room's newest [`AGENT_WATCH_TAIL`] and no more.
    pub fn post_at_once(&self, messages: impl IntoIterator<Item = Msg>) {
        self.post_telling(messages, AGENT_WATCH_TAIL);
    }

    /// `messages` are written in one piece, of which the worker tells a watch the last
    /// `told`.
    pub fn post_telling(&self, messages: impl IntoIterator<Item = Msg>, told: usize) {
        let mut state = self.state.lock().unwrap();
        state.messages.extend(messages);
        let from = state.messages.len().saturating_sub(told);
        if state.watched {
            self.fake.watched(state.messages[from..].to_vec());
        }
    }

    /// Older messages are loaded into the room, or one missed in a gap of the sync:
    /// `message` appears before the one with the id `before`.
    pub fn insert_before(&self, before: &str, message: Msg) {
        let mut state = self.state.lock().unwrap();
        let at = state
            .messages
            .iter()
            .position(|known| known.event_id == before)
            .expect("the message is in the room");
        state.messages.insert(at, message);
        tell_watched(&state, &self.fake.events);
    }

    /// A message changes (edited, deleted, decrypted at last).
    pub fn change(&self, event_id: &str, change: impl FnOnce(&mut Msg)) {
        let mut state = self.state.lock().unwrap();
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.event_id == event_id)
            .expect("the message is in the room");
        change(message);
        tell_watched(&state, &self.fake.events);
    }

    /// The server has let go of the message `event_id`, and knows nothing of it any more.
    pub fn remove(&self, event_id: &str) {
        let mut state = self.state.lock().unwrap();
        state.messages.retain(|known| known.event_id != event_id);
    }

    /// The texts sent to the room so far.
    pub fn sent(&self) -> Vec<String> {
        self.state.lock().unwrap().sent.clone()
    }

    /// The message `event_id` holds a file that its sender calls `name`.
    pub fn put_file(&self, event_id: &str, name: &str, bytes: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        state
            .files
            .insert(event_id.to_owned(), (name.to_owned(), bytes));
    }

    /// From now on files stay on their way, or no longer do (those on their way
    /// arrive).
    pub fn slow_files(&self, slow: bool) {
        let mut state = self.state.lock().unwrap();
        state.slow = slow;
        if !slow {
            for (request, event_id) in std::mem::take(&mut state.fetching) {
                let event = fetched(&state, request, &event_id);
                let _ = self.fake.events.send(MatrixEvent::Agent(event));
            }
            for (request, file) in std::mem::take(&mut state.sending) {
                let event = file_sent(&mut state, request, *file);
                let _ = self.fake.events.send(MatrixEvent::Agent(event));
            }
            tell_watched(&state, &self.fake.events);
        }
    }

    /// The messages whose files the worker was asked to fetch.
    pub fn fetched(&self) -> Vec<String> {
        self.state.lock().unwrap().fetched.clone()
    }

    /// The files that were sent to the room.
    pub fn sent_files(&self) -> Vec<SentFile> {
        self.state.lock().unwrap().sent_files.clone()
    }

    /// How many files wait to be sent (see [`World::slow_files`]).
    pub fn sending(&self) -> usize {
        self.state.lock().unwrap().sending.len()
    }

    /// How many requests the worker was told to give up.
    pub fn given_up(&self) -> usize {
        self.state.lock().unwrap().given_up.len()
    }

    /// The texts sent as answers, each with the message it answers.
    pub fn replies(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().replies.clone()
    }

    /// The messages that were changed: id, the signature asked for, the new text.
    pub fn edits(&self) -> Vec<(String, String, String)> {
        self.state.lock().unwrap().edits.clone()
    }

    /// The reactions of the account: the message, and the key.
    pub fn reactions(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().reactions.clone()
    }

    /// Waits until `reached` says so of the world.
    pub async fn until(&self, what: &str, reached: impl Fn(&Self) -> bool) {
        let waiting = async {
            while !reached(self) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .unwrap_or_else(|_| panic!("never happened: {what}"));
    }

    /// The retry key of everything that was to be sent, in order.
    pub fn keys(&self) -> Vec<Option<String>> {
        self.state.lock().unwrap().keys.clone()
    }

    /// The rooms the worker was asked about, each once.
    pub fn rooms_asked(&self) -> Vec<String> {
        let mut rooms = self.state.lock().unwrap().rooms.clone();
        rooms.sort();
        rooms.dedup();
        rooms
    }

    /// What `serve` asked of the worker that it never may.
    pub fn odd(&self) -> Vec<String> {
        self.state.lock().unwrap().odd.clone()
    }

    /// How many reads the worker has answered.
    pub fn reads(&self) -> usize {
        self.state.lock().unwrap().reads
    }

    /// How many pages before a message the worker was asked for.
    pub fn pages(&self) -> usize {
        self.state.lock().unwrap().pages
    }

    /// From now on no page before a message is to be had, or they are again.
    pub fn fail_pages(&self, fail: bool) {
        self.state.lock().unwrap().pages_fail = fail;
    }

    /// How often one message was looked up on its own.
    pub fn finds(&self) -> usize {
        self.state.lock().unwrap().finds.len()
    }

    /// The messages that were looked up on their own, in the order they were asked for.
    pub fn found(&self) -> Vec<String> {
        self.state.lock().unwrap().finds.clone()
    }

    /// From now on no message can be looked up on its own, or it can again.
    pub fn fail_finds(&self, fail: bool) {
        self.state.lock().unwrap().finds_fail = fail;
    }

    /// From now on nobody hears whether a message was found, or they do again.
    pub fn hang_finds(&self, hang: bool) {
        self.state.lock().unwrap().finds_hang = hang;
    }

    /// The message `event_id` is edited to say `body`. The edit stands at the room's end,
    /// so a page of older messages holds the message without it.
    pub fn edit_later(&self, event_id: &str, body: &str) {
        let mut state = self.state.lock().unwrap();
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.event_id == event_id)
            .expect("the message is in the room");
        let before = message.clone();
        message.body = body.to_owned();
        message.edited = true;
        state.unedited.entry(event_id.to_owned()).or_insert(before);
        tell_watched(&state, &self.fake.events);
    }

    /// The sync has not brought the message `event_id` yet, or it has: a read does not
    /// show it, and the server knows it.
    pub fn unsynced(&self, event_id: &str, unsynced: bool) {
        let mut state = self.state.lock().unwrap();
        if unsynced {
            state.unsynced.insert(event_id.to_owned());
        } else {
            state.unsynced.remove(event_id);
        }
    }

    /// Before the message `event_id` stand `pages` pages of events that are no messages.
    pub fn quiet_before(&self, event_id: &str, pages: usize) {
        self.state
            .lock()
            .unwrap()
            .quiet
            .insert(event_id.to_owned(), pages);
    }

    /// From now on a read shows no message, or it does again.
    pub fn blank(&self, blank: bool) {
        self.state.lock().unwrap().blank = blank;
    }

    /// Waits until the worker has answered `reads` reads in all. (A wait listens
    /// first and reads then: once its read is answered, what is posted is news.)
    pub async fn until_reads(&self, reads: usize) {
        let reached = async {
            while self.reads() < reads {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), reached)
            .await
            .unwrap_or_else(|_| panic!("the room was not read {reads} times"));
    }

    /// Waits until the room is watched (or no longer is).
    pub async fn until_watched(&self, watched: bool) {
        let reached = async {
            while self.state.lock().unwrap().watched != watched {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), reached)
            .await
            .unwrap_or_else(|_| panic!("the room never was watched: {watched}"));
    }

    pub async fn stop(mut self) {
        self.fake.stop().await;
        self.player.abort();
    }
}

/// The `limit` messages before `before`. As with the real worker, a page ends where so much
/// stands that is no message that it is not looked through at once.
fn page_of(state: &State, before: &str, limit: usize) -> Option<Page> {
    // Inside such a part of the room: `$quiet-<how many more>-<the message after it>`.
    let (before, inside) = match before.strip_prefix("$quiet-") {
        Some(rest) => {
            let (left, id) = rest.split_once('-')?;
            (id, left.parse::<usize>().ok())
        }
        None => (before, None),
    };
    let at = state.messages.iter().position(|m| m.event_id == before)?;
    let quiet = |id: &str| state.quiet.get(id).copied().unwrap_or(0);
    let left = inside.unwrap_or_else(|| quiet(before));
    if left > 0 {
        return Some(Page {
            next: Some(format!("$quiet-{}-{before}", left - 1)),
            ..Page::default()
        });
    }
    let mut from = at;
    while from > 0 && at - from < limit {
        from -= 1;
        if quiet(&state.messages[from].event_id) > 0 {
            break;
        }
    }
    let messages: Vec<Msg> = state.messages[from..at]
        .iter()
        .map(|m| state.unedited.get(&m.event_id).unwrap_or(m).clone())
        .collect();
    let start = from == 0 && messages.first().is_none_or(|m| quiet(&m.event_id) == 0);
    Some(Page {
        messages,
        start,
        next: None,
    })
}

fn tell_watched(state: &State, events: &crate::matrix::MatrixEventTx) {
    if state.watched {
        let _ = events.send(MatrixEvent::Agent(AgentEvent::Watched {
            room_id: ROOM.to_owned(),
            messages: state.messages.clone(),
        }));
    }
}

/// The answer to a fetch of the file of `event_id`.
fn fetched(state: &State, request: u64, event_id: &str) -> AgentEvent {
    AgentEvent::Fetched {
        request,
        result: state
            .files
            .get(event_id)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| "could not fetch the file".to_owned()),
    }
}

/// The file `file` is in the room now.
fn file_sent(state: &mut State, request: u64, file: FileToSend) -> AgentEvent {
    let FileToSend {
        name,
        bytes,
        signature,
        caption,
        reply_to,
        key: _,
        place: _,
    } = file;
    let said = caption.clone().unwrap_or_else(|| {
        let signature = signature.as_deref().unwrap_or_default();
        format!("{signature}{name}")
    });
    state.sent_files.push(SentFile {
        name,
        bytes,
        signature,
        caption,
        reply_to: reply_to.clone(),
    });
    let id = format!("$file-{}", state.sent_files.len());
    state.messages.push(Msg {
        reply_to,
        kind: "file".to_owned(),
        ..own(&id, &said)
    });
    AgentEvent::Sent {
        request,
        result: Ok(id),
    }
}

const NO_ROOM: &str = "the account is not in this room";
const NO_MESSAGE: &str = super::proto::NO_SUCH_MESSAGE;

/// The worker's part: answers what `serve` asks about [`ROOM`], and notes the rest.
async fn play(
    mut commands: UnboundedReceiver<MatrixCmd>,
    events: crate::matrix::MatrixEventTx,
    state: Arc<Mutex<State>>,
) {
    let tell = |event: AgentEvent| {
        let _ = events.send(MatrixEvent::Agent(event));
    };
    while let Some(command) = commands.recv().await {
        let mut state = state.lock().unwrap();
        let command = match command {
            MatrixCmd::Agent(command) => command,
            MatrixCmd::Shutdown | MatrixCmd::Abandon => continue,
            other => {
                state.odd.push(other.describe());
                continue;
            }
        };
        let room_id = match &command {
            AgentCmd::Send { room_id, .. }
            | AgentCmd::Read { room_id, .. }
            | AgentCmd::Watch { room_id }
            | AgentCmd::Unwatch { room_id }
            | AgentCmd::Reply { room_id, .. }
            | AgentCmd::Page { room_id, .. }
            | AgentCmd::Edit { room_id, .. }
            | AgentCmd::React { room_id, .. }
            | AgentCmd::Find { room_id, .. }
            | AgentCmd::Upload { room_id, .. } => Some(room_id),
            AgentCmd::Fetch { .. } | AgentCmd::GiveUp { .. } => None,
        };
        let key = match &command {
            AgentCmd::Send { key, .. }
            | AgentCmd::Reply { key, .. }
            | AgentCmd::Edit { key, .. } => Some(key),
            AgentCmd::Upload { file, .. } => Some(&file.key),
            _ => None,
        };
        let key = key.map(|key| key.as_ref().map(|key| key.as_str().to_owned()));
        state.keys.extend(key);
        let known = room_id.is_none_or(|room_id| room_id == ROOM);
        state.rooms.extend(room_id.cloned());
        let place = |state: &State, event_id: &str| {
            state
                .messages
                .iter()
                .position(|message| known && message.event_id == event_id)
        };
        match command {
            AgentCmd::Send { request, text, .. } => {
                if !known {
                    tell(AgentEvent::Sent {
                        request,
                        result: Err(NO_ROOM.to_owned()),
                    });
                    continue;
                }
                state.sent.push(text.clone());
                let event_id = format!("$sent-{}", state.sent.len());
                state.messages.push(own(&event_id, &text));
                tell(AgentEvent::Sent {
                    request,
                    result: Ok(event_id),
                });
                tell_watched(&state, &events);
            }
            AgentCmd::Read { request, limit, .. } => {
                state.reads += 1;
                let limit = if state.blank { 0 } else { limit };
                let messages: Vec<Msg> = state
                    .messages
                    .iter()
                    .filter(|message| !state.unsynced.contains(&message.event_id))
                    .cloned()
                    .collect();
                let skip = messages.len().saturating_sub(limit);
                tell(AgentEvent::Read {
                    request,
                    result: if known {
                        Ok(messages[skip..].to_vec().into())
                    } else {
                        Err(NO_ROOM.to_owned())
                    },
                });
            }
            AgentCmd::Watch { room_id } if !known => tell(AgentEvent::WatchEnded {
                room_id,
                reason: NO_ROOM.to_owned(),
            }),
            AgentCmd::Watch { .. } => {
                state.watched = true;
                tell_watched(&state, &events);
            }
            AgentCmd::Unwatch { .. } => {
                if known {
                    state.watched = false;
                }
            }
            AgentCmd::Reply {
                request,
                event_id,
                text,
                ..
            } => {
                if place(&state, &event_id).is_none() {
                    tell(AgentEvent::Sent {
                        request,
                        result: Err(NO_MESSAGE.to_owned()),
                    });
                    continue;
                }
                state.replies.push((event_id.clone(), text.clone()));
                let id = format!("$reply-{}", state.replies.len());
                state.messages.push(Msg {
                    reply_to: Some(event_id),
                    ..own(&id, &text)
                });
                tell(AgentEvent::Sent {
                    request,
                    result: Ok(id),
                });
                tell_watched(&state, &events);
            }
            AgentCmd::Page {
                request,
                before,
                limit,
                ..
            } => {
                state.pages += 1;
                tell(AgentEvent::Read {
                    request,
                    result: match page_of(&state, &before, limit) {
                        _ if state.pages_fail => Err("could not load older messages".to_owned()),
                        Some(page) if known => Ok(page),
                        _ => Err(NO_MESSAGE.to_owned()),
                    },
                });
            }
            AgentCmd::Edit {
                request,
                event_id,
                signature,
                text,
                ..
            } => {
                let at = place(&state, &event_id);
                let result = match at.and_then(|at| state.messages.get_mut(at)) {
                    None => Err(NO_MESSAGE.to_owned()),
                    // As the real worker checks it (`matrix::agent::single`).
                    Some(message) if !message.own || !message.body.starts_with(&signature) => {
                        Err("the message is not signed with this agent's name".to_owned())
                    }
                    Some(message) => {
                        message.body.clone_from(&text);
                        message.edited = true;
                        state.edits.push((event_id, signature, text));
                        Ok(format!("$edit-{}", state.edits.len()))
                    }
                };
                tell(AgentEvent::Sent { request, result });
                tell_watched(&state, &events);
            }
            AgentCmd::React {
                request,
                event_id,
                key,
                ..
            } => {
                let at = place(&state, &event_id);
                let result = match at.and_then(|at| state.messages.get_mut(at)) {
                    None => Err(NO_MESSAGE.to_owned()),
                    Some(message) => {
                        let already = message.reactions.iter().any(|known| known.key == key);
                        if !already {
                            message.reactions.push(Reaction {
                                key: key.clone(),
                                count: 1,
                            });
                            state.reactions.push((event_id, key));
                        }
                        Ok(already)
                    }
                };
                tell(AgentEvent::Reacted { request, result });
                tell_watched(&state, &events);
            }
            AgentCmd::Find {
                request, event_id, ..
            } => {
                state.finds.push(event_id.clone());
                if state.finds_hang {
                    continue;
                }
                let result = match place(&state, &event_id).map(|at| &state.messages[at]) {
                    _ if state.finds_fail => Err("could not load the message".to_owned()),
                    None => Err(NO_MESSAGE.to_owned()),
                    Some(message) => {
                        let file = state.files.get(&event_id);
                        Ok(Box::new(Found {
                            message: message.clone(),
                            name: file.map(|(name, _)| name.clone()),
                            file: file
                                .map(|_| HeldFile::for_test(event_id.trim_start_matches('$')))
                                .ok_or("there is no file in this message"),
                        }))
                    }
                };
                tell(AgentEvent::Found { request, result });
            }
            AgentCmd::Fetch { request, file } => {
                let event_id = format!("${}", file.id());
                state.fetched.push(event_id.clone());
                if state.slow {
                    state.fetching.push((request, event_id));
                } else {
                    tell(fetched(&state, request, &event_id));
                }
            }
            AgentCmd::Upload { request, file, .. } => {
                let answers = file.reply_to.as_deref();
                let refused = if !known {
                    Some(NO_ROOM)
                } else if answers.is_some_and(|id| place(&state, id).is_none()) {
                    Some(NO_MESSAGE)
                } else {
                    None
                };
                if let Some(why) = refused {
                    tell(AgentEvent::Sent {
                        request,
                        result: Err(why.to_owned()),
                    });
                } else if state.slow {
                    state.sending.push((request, file));
                } else {
                    tell(file_sent(&mut state, request, *file));
                    tell_watched(&state, &events);
                }
            }
            AgentCmd::GiveUp { request } => {
                state.given_up.push(request);
                state.fetching.retain(|(waiting, _)| *waiting != request);
                state.sending.retain(|(waiting, _)| *waiting != request);
            }
        }
    }
}
