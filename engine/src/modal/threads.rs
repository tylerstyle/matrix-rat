//! The window with the threads of a room: the pages that the homeserver sends and the threads that
//! the loaded messages know of in one list, and the filter that is typed over it.
//!
//! Asking for the pages is in `app/thread_list.rs`.

use crate::lineedit::LineEdit;
use crate::lists::Place;

/// How far the server's list of a room's threads has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadsLoad {
    /// A page is on its way.
    Loading,
    /// There is more: from where `next` says, or without that all of it, from the start. (The
    /// connection was down, or stopped before the first page was here.)
    More,
    /// All of it is here.
    Done,
    /// The server has no such list or could not give it: only the threads in the
    /// room's loaded messages are known.
    Failed,
}

/// Pop-up listing the threads of a room, newest activity first.
#[derive(Clone)]
pub struct ThreadsPopup {
    pub room_id: String,
    pub room_name: String,
    /// Tags the requests of this listing; answers to an earlier one are dropped.
    pub generation: u64,
    pub filter: LineEdit,
    /// Only threads the user started or answered in.
    pub mine: bool,
    /// From the server, in its order, each thread once.
    pub listed: Vec<crate::model::ThreadInfo>,
    /// Known from the room's loaded messages, newest first.
    pub local: Vec<crate::model::ThreadInfo>,
    /// Where the server's list continues.
    pub next: Option<String>,
    /// Where the page on its way was asked from: a server that answers with the same
    /// place again has no more.
    pub asked: Option<String>,
    pub load: ThreadsLoad,
    /// What the window says where the server's list did not come.
    failure: String,
    /// What the list shows: what passes the filter.
    pub shown: Vec<crate::model::ThreadInfo>,
    /// The row after the threads is the one that loads more.
    pub place: Place,
}

/// Hand-written: the room, names, text and the server's token stay out of logs.
impl std::fmt::Debug for ThreadsPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsPopup")
            .field("generation", &self.generation)
            .field("mine", &self.mine)
            .field("listed", &self.listed.len())
            .field("local", &self.local.len())
            .field("shown", &self.shown.len())
            .field("load", &self.load)
            .field("selected", &self.place.selected)
            .finish_non_exhaustive()
    }
}

impl ThreadsPopup {
    /// The most threads one listing holds, however many pages the server offers.
    pub const MAX_THREADS: usize = 500;
    pub const FILTER_MAX_BYTES: usize = 256;

    /// `load`: how the server's list begins. [`ThreadsLoad::Done`] where the threads of the
    /// loaded messages are all there is (the demo).
    pub fn new(
        room_id: String,
        room_name: String,
        generation: u64,
        local: Vec<crate::model::ThreadInfo>,
        load: ThreadsLoad,
    ) -> Self {
        let mut popup = Self {
            room_id,
            room_name,
            generation,
            filter: LineEdit::new().with_max_bytes(Self::FILTER_MAX_BYTES),
            mine: false,
            listed: Vec::new(),
            local,
            next: None,
            asked: None,
            load,
            failure: String::new(),
            shown: Vec::new(),
            place: Place::default(),
        };
        popup.refresh();
        popup
    }

    /// Starts the listing over (for "only mine" switched on or off), as `generation`.
    pub fn restart(&mut self, generation: u64, load: ThreadsLoad) {
        self.generation = generation;
        self.listed.clear();
        self.next = None;
        self.asked = None;
        self.load = load;
        self.place.restart();
        self.refresh();
    }

    /// Whether a row after the threads loads more of them (or says that more is
    /// on its way).
    pub fn more_row(&self) -> bool {
        match self.load {
            ThreadsLoad::More => true,
            ThreadsLoad::Loading => !self.listed.is_empty(),
            ThreadsLoad::Done | ThreadsLoad::Failed => false,
        }
    }

    pub fn rows(&self) -> usize {
        self.shown.len() + usize::from(self.more_row())
    }

    pub fn thread_at(&self, row: usize) -> Option<&crate::model::ThreadInfo> {
        self.shown.get(row)
    }

    /// Takes the next page of the server's list. Threads it has listed already are
    /// not listed twice.
    pub fn add_page(&mut self, threads: Vec<crate::model::ThreadInfo>, next: Option<String>) {
        for mut thread in threads {
            if self.listed.len() >= Self::MAX_THREADS {
                break;
            }
            if self.listed.iter().any(|known| known.root == thread.root) {
                continue;
            }
            // The room's loaded messages follow the thread as it changes.
            if let Some(known) = self.local.iter().find(|known| known.root == thread.root) {
                thread.unread = known.unread;
            }
            self.listed.push(thread);
        }
        let again = next.is_some() && next == self.asked;
        self.next = next.filter(|_| !again && self.listed.len() < Self::MAX_THREADS);
        self.asked = None;
        self.load = if self.next.is_some() {
            ThreadsLoad::More
        } else {
            ThreadsLoad::Done
        };
        self.refresh();
    }

    /// The page on its way does not come, because of `why`.
    pub fn failed(&mut self, why: &str) {
        self.next = None;
        self.asked = None;
        self.load = ThreadsLoad::Failed;
        self.failure = format!("Could not load the server's thread list: {why}");
        self.refresh();
    }

    /// That the server's list did not come, and why.
    pub fn failure(&self) -> Option<&str> {
        (self.load == ThreadsLoad::Failed).then_some(self.failure.as_str())
    }

    /// The page on its way does not come, because the connection stopped: it can be asked for
    /// again.
    pub fn stop_waiting(&mut self) {
        if self.load == ThreadsLoad::Loading {
            self.load = ThreadsLoad::More;
            self.asked = None;
            self.refresh();
        }
    }

    /// Works out what the list shows, keeping the selection on its thread. Threads
    /// of the loaded messages that the server did not list are added once its list
    /// is complete, or when it has none, and stand alone until it could be asked for that.
    pub fn refresh(&mut self) {
        let keep = self.thread_at(self.place.selected).map(|t| t.root.clone());
        let words: Vec<String> = self
            .filter
            .as_str()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = |thread: &crate::model::ThreadInfo| {
            let hay = format!("{} {}", thread.sender, thread.text).to_lowercase();
            words.iter().all(|word| hay.contains(word.as_str()))
        };
        let with_extra = match self.load {
            ThreadsLoad::Done | ThreadsLoad::Failed => true,
            ThreadsLoad::More => self.lacks_first_page(),
            ThreadsLoad::Loading => false,
        };
        let extra = self.local.iter().filter(|thread| {
            with_extra
                && (!self.mine || thread.mine)
                && !self.listed.iter().any(|known| known.root == thread.root)
        });
        self.shown = self
            .listed
            .iter()
            .chain(extra)
            .filter(|thread| matches(thread))
            .cloned()
            .collect();
        // On the row that loads more, the selection lands on the first new thread.
        let kept = keep.and_then(|root| self.shown.iter().position(|t| t.root == root));
        let last = self.rows().saturating_sub(1);
        self.place
            .select(kept.unwrap_or(self.place.selected.min(last)));
    }

    /// The server was not asked yet, or its answer did not come.
    pub fn lacks_first_page(&self) -> bool {
        self.load == ThreadsLoad::More && self.next.is_none()
    }

    /// The selection has come near the end of what is loaded, and the server has more.
    pub fn wants_more(&self) -> bool {
        self.load == ThreadsLoad::More && self.place.selected + 3 >= self.rows()
    }

    /// The end of what is loaded is on screen, and the server has more.
    pub fn shows_end(&self) -> bool {
        self.load == ThreadsLoad::More
            && self.place.scroll + self.place.page.max(1) >= self.shown.len()
    }
}
