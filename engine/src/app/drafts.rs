//! Drafts that survive a restart. Unsent text already stays with its room or thread
//! while the app runs; here it is also handed to the worker, which keeps it in the
//! session's store: when a conversation is left, after a pause in typing, and at quit.
//! The worker reports what is stored when a conversation is opened for the first time.
//! That may take a moment, and the user need not wait for it: a stored draft they have not
//! seen is never written over ([`Drafts::told`]), but put above what they wrote meanwhile
//! ([`App::on_stored_draft`]), and Enter does not send it along
//! ([`App::hold_unseen_draft`]).
//!
//! Only the text of a new message is kept. An edit is not a draft (the draft put aside
//! for it is), and a reply is stored as plain text: what it answered is not restored.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::attach::Scope;
use super::typed::Input;
use super::{App, ComposeMode};
use crate::action::{Action, Pane};
use crate::keymap::Context;
use crate::matrix::{LastDraft, MatrixCmd, below_stored, holds};
use crate::model::ItemRef;
#[cfg(test)]
use crate::model::RoomKind;
use crate::time::Instant;

/// Current on-disk schema version for `pending-drafts.json`.
const PENDING_DRAFTS_VERSION: u32 = 1;
/// Label appended when setting aside an unreadable or malformed `pending-drafts.json`.
#[cfg(not(target_family = "wasm"))]
const PENDING_DRAFTS_DAMAGED_LABEL: &str = "damaged";

/// One unsaved conversation draft persisted locally if the user quits while the worker
/// is down.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDraft {
    pub room_id: String,
    pub thread: Option<String>,
    pub text: String,
    /// It was written while the user had not been told yet what the store holds there: that
    /// stays, above it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub below_stored: bool,
}

/// Hand-written: never print room IDs, thread IDs, or draft text in logs/`Debug`.
impl std::fmt::Debug for PendingDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDraft")
            .field("in_thread", &self.thread.is_some())
            .field("bytes", &self.text.len())
            .field("below_stored", &self.below_stored)
            .finish()
    }
}

/// Account-scoped payload written to `pending-drafts.json` when quitting with offline
/// drafts that could not yet be handed to a live Matrix worker.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDraftsFile {
    pub version: u32,
    pub owner: String,
    pub drafts: Vec<PendingDraft>,
}

impl PendingDraftsFile {
    /// `drafts` of `owner`, in the order of their conversations.
    fn new(owner: String, drafts: HashMap<Scope, OfflineDraft>) -> Self {
        let mut drafts: Vec<PendingDraft> = drafts
            .into_iter()
            .map(|((room_id, thread), draft)| PendingDraft {
                room_id,
                thread,
                text: draft.text,
                below_stored: draft.below_stored,
            })
            .collect();
        drafts.sort_by(|a, b| {
            a.room_id
                .cmp(&b.room_id)
                .then_with(|| a.thread.cmp(&b.thread))
        });
        Self {
            version: PENDING_DRAFTS_VERSION,
            owner,
            drafts,
        }
    }
}

/// Hand-written: never print user IDs, room IDs, thread IDs, or draft text in `Debug`.
impl std::fmt::Debug for PendingDraftsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDraftsFile")
            .field("version", &self.version)
            .field("has_owner", &!self.owner.is_empty())
            .field("drafts", &self.drafts.len())
            .finish()
    }
}

#[cfg(not(target_family = "wasm"))]
#[derive(Deserialize)]
struct PendingDraftsVersion {
    version: u32,
}

/// Result of inspecting `pending-drafts.json` once a session reaches `LoggedIn`.
/// Never deletes the file on load: callers remove it only after flushing the drafts to
/// the live worker of the matching account.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, PartialEq, Eq)]
pub enum PendingDraftsLoad {
    /// No pending-drafts file existed on disk.
    Missing,
    /// The file belongs to a different account; left untouched on disk.
    OtherOwner,
    /// Written by a newer matrix-rat version, not a regular file (e.g. symlink/FIFO),
    /// or damaged and could not be moved aside; left untouched on disk and not overwritten.
    Locked,
    /// Unreadable, oversized, or malformed; moved aside to `pending-drafts.json.damaged`.
    DamagedSetAside,
    /// Parsed drafts belonging to the logged-in account, ready to merge and flush.
    Ready(Vec<PendingDraft>),
}

/// A draft to be handed to the worker once there is one.
#[derive(Clone)]
struct OfflineDraft {
    text: String,
    /// See [`PendingDraft::below_stored`].
    below_stored: bool,
}

/// Per-account offline drafts held inside [`OfflineDrafts`].
#[derive(Default)]
struct OwnerOfflineDrafts {
    /// Drafts edited while offline, carried across a crash/restart from recent saves, or
    /// loaded from `pending-drafts.json` and not yet handed to a live `LoggedIn` worker.
    /// Persisted to `pending-drafts.json` if the user quits before reconnecting.
    dirty: HashMap<Scope, OfflineDraft>,
    /// Older `SaveDraft` entries kept in memory only for reconnect re-sync; never written
    /// to plaintext `pending-drafts.json` on quit because they were already sent well
    /// before the outage.
    resend_only: HashMap<Scope, OfflineDraft>,
    /// Drafts waiting to be applied into `rooms`, `threads.drafts`, or the open composer
    /// once `MatrixEvent::Rooms` arrives.
    pending_restore: HashMap<Scope, String>,
}

impl OwnerOfflineDrafts {
    fn is_empty(&self) -> bool {
        self.dirty.is_empty() && self.resend_only.is_empty() && self.pending_restore.is_empty()
    }
}

/// What the stores of an account had that it got in this run, each after a session that ended
/// for good. (Of the store before them this run may have kept drafts, and the drafts file is
/// older than these.)
#[derive(Default)]
struct NewStore {
    /// What they held of their own for the conversations this run was told of: not what this
    /// run put there. The user may not have seen it, and no text of the drafts file takes its
    /// place.
    held: HashMap<Scope, String>,
    /// The conversations whose draft in the one there is now was told.
    told: HashSet<Scope>,
}

/// Offline drafts held on `App` outside `Drafts` so session resets (`NeedReauth`,
/// `NeedLogin`, `Blocked`) never discard unsent drafts. Only an explicit user logout
/// clears them; only a `LoggedIn` for the matching account flushes them into the store.
///
/// The browser shell keeps no on-disk offline-drafts file; `pending-drafts.json` is
/// persisted only by the terminal shell on quit.
#[derive(Default)]
pub struct OfflineDrafts {
    /// Most recent account that recorded or restored offline drafts (`@user:server`),
    /// chosen first if quitting while disconnected.
    active_owner: Option<String>,
    /// Drafts keyed by account ID so switching accounts (e.g. `NeedLogin` -> account B)
    /// neither leaks account A's drafts to account B nor drops account B's offline drafts.
    by_owner: HashMap<String, OwnerOfflineDrafts>,
    /// Account whose `pending-drafts.json` file was already merged and flushed in this
    /// run, so a repeated `LoggedIn` or a failed file removal can never apply it twice.
    applied_file_owner: Option<String>,
    /// The conversations of that file whose draft the store has not said it holds
    /// ([`MatrixEvent::DraftSaved`]), with the draft as it is now. Until then the file is
    /// what keeps it, and stays; a quit before then writes these again.
    ///
    /// [`MatrixEvent::DraftSaved`]: crate::matrix::MatrixEvent::DraftSaved
    file_waits: HashMap<Scope, OfflineDraft>,
    /// The store has taken drafts of that file: it is to hold `file_waits` only, or to go.
    file_changed: bool,
    /// The shell has got what the file is to hold and has not asked again, so it may still be
    /// writing it.
    file_is_written: bool,
    /// The account whose file may still be read in this run.
    file_due: Option<String>,
    /// While that is so: what the store this run began with held for the conversations the user
    /// was shown its draft of. A text of the file that is in there was stored by an earlier
    /// run, which ended before it could remove the file. Empty where only this run is known to
    /// have written. What a new store tells is not in it ([`Self::new_stores`]): the file knows
    /// nothing of that, and takes the place of none of it.
    first_told: HashMap<Scope, String>,
    /// The app was quit without a session, and the file is written: what an earlier one
    /// still says of its store changes nothing in it.
    file_is_last: bool,
    /// A session has ended for good in this run, so the store of the next one is a new one:
    /// see [`Self::a_new_store_comes`].
    store_is_new: bool,
    /// Where the store there was has got drafts since: see [`Self::drafts_came_back`].
    came_back: HashSet<Scope>,
    /// The number of the note by which that was said last ([`App::on_drafts_came_back`]).
    note_heard: Option<u64>,
    /// What the new stores of each account had of their own.
    new_stores: HashMap<String, NewStore>,
    /// The account whose session has ended, and the drafts that its store was given last
    /// ([`App::tell_last_drafts`]). Those it says it has are let go of ([`Self::let_go`]).
    given: Option<(String, HashMap<Scope, String>)>,
    /// True when the on-disk file belongs to a newer version, could not be read within
    /// the timeout, or could not be set aside; quitting will not overwrite it.
    file_locked: bool,
    /// The account's `pending-drafts.json` as read but not merged yet (the worker was
    /// down when it came): a quit before the merge writes it back below this run's
    /// edits instead of over it.
    unmerged_file: Option<(String, Vec<PendingDraft>)>,
    /// By account, the message that was begun in the "New chat" window as the session ended.
    /// Its chat is not there, so it is no draft: the window opens again with it
    /// ([`App::reopen_begun_chat`]).
    pub(super) kept_chats: HashMap<String, super::begun::KeptChat>,
}

/// Hand-written: never print account IDs, room IDs, thread IDs, or draft text.
impl std::fmt::Debug for OfflineDrafts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dirty: usize = self.by_owner.values().map(|b| b.dirty.len()).sum();
        let resend_only: usize = self.by_owner.values().map(|b| b.resend_only.len()).sum();
        let pending_restore: usize = self
            .by_owner
            .values()
            .map(|b| b.pending_restore.len())
            .sum();
        f.debug_struct("OfflineDrafts")
            .field("has_owner", &self.active_owner.is_some())
            .field("owners", &self.by_owner.len())
            .field("dirty", &dirty)
            .field("resend_only", &resend_only)
            .field("pending_restore", &pending_restore)
            .field("file_applied", &self.applied_file_owner.is_some())
            .field("file_waits", &self.file_waits.len())
            .field("file_changed", &self.file_changed)
            .field("file_is_written", &self.file_is_written)
            .field("file_due", &self.file_due.is_some())
            .field("first_told", &self.first_told.len())
            .field("file_is_last", &self.file_is_last)
            .field("store_is_new", &self.store_is_new)
            .field("came_back", &self.came_back.len())
            .field("note_heard", &self.note_heard.is_some())
            .field("new_stores", &self.new_stores.len())
            .field(
                "given",
                &self.given.as_ref().map(|(_, drafts)| drafts.len()),
            )
            .field("file_locked", &self.file_locked)
            .field(
                "unmerged_file",
                &self.unmerged_file.as_ref().map(|(_, drafts)| drafts.len()),
            )
            .field("kept_chats", &self.kept_chats.len())
            .finish()
    }
}

impl OfflineDrafts {
    pub(super) fn clear(&mut self) {
        self.active_owner = None;
        self.by_owner.clear();
        self.applied_file_owner = None;
        self.file_waits.clear();
        self.file_changed = false;
        self.file_is_written = false;
        self.file_is_last = false;
        self.store_is_new = false;
        self.came_back.clear();
        self.note_heard = None;
        self.new_stores.clear();
        self.given = None;
        self.no_file_due();
        self.file_locked = false;
        self.unmerged_file = None;
        self.kept_chats.clear();
    }

    /// The file of `user_id` is going to be read.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn file_due_for(&mut self, user_id: &str) {
        if self.file_due.as_deref() != Some(user_id) {
            self.first_told.clear();
            self.file_due = Some(user_id.to_owned());
        }
    }

    /// The session ends, and this run has written the drafts of `scopes`: what the next one
    /// tells of them is no draft from before, unless this one was told that already.
    fn written_before_the_file<'a>(&mut self, scopes: impl Iterator<Item = &'a Scope>) {
        if self.file_due.is_some() {
            for scope in scopes {
                if !self.is_new(scope) {
                    self.first_told.entry(scope.clone()).or_default();
                }
            }
        }
    }

    /// No file will be read any more: it was, or there is none.
    fn no_file_due(&mut self) {
        self.file_due = None;
        self.first_told = HashMap::new();
    }

    /// Whether nothing on the disk takes the place of what came back into the store: no file is
    /// left that this run has not read, and what it changes in one is written. (One that cannot
    /// be read may be at the next start.)
    pub(super) fn file_is_settled(&self) -> bool {
        self.file_due.is_none() && !self.file_changed && !self.file_is_written
    }

    /// Whether `text` of the file was in the store as it told its draft: the user was shown it,
    /// and whatever they did with it since stays so.
    fn was_stored_before(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let first = self.first_told.get(scope).map_or("", String::as_str);
        !text.trim().is_empty()
            && (holds(first, text) || holds(self.held_by_new_stores(owner, scope), text))
    }

    /// `draft` of `scope` goes to the store, or is kept until there is a worker. True if the
    /// file waits for its being stored.
    fn note_in_file(&mut self, owner: Option<&str>, scope: &Scope, draft: &OfflineDraft) -> bool {
        if owner.is_none() || owner != self.applied_file_owner.as_deref() {
            return false;
        }
        let Some(waiting) = self.file_waits.get_mut(scope) else {
            return false;
        };
        *waiting = draft.clone();
        true
    }

    /// The file is to hold `draft` as well.
    #[cfg(not(target_family = "wasm"))]
    fn keep_in_file(&mut self, owner: String, scope: Scope, draft: OfflineDraft) {
        if self.file_locked {
            return;
        }
        if !self.is_file_applied_for(&owner) {
            self.file_waits.clear();
            self.applied_file_owner = Some(owner);
        }
        self.file_waits.insert(scope, draft);
        self.file_changed = true;
    }

    /// The file need not wait for `scope` any more.
    fn no_wait_for(&mut self, scope: &Scope) {
        if !self.file_is_last {
            self.file_changed |= self.file_waits.remove(scope).is_some();
        }
    }

    pub(super) fn mark_file_locked(&mut self) {
        self.file_locked = true;
    }

    pub(super) fn clear_file_locked(&mut self) {
        self.file_locked = false;
    }

    pub(super) fn is_file_applied_for(&self, user_id: &str) -> bool {
        self.applied_file_owner.as_deref() == Some(user_id)
    }

    fn prune_owner(&mut self, owner: &str) {
        if self
            .by_owner
            .get(owner)
            .is_some_and(OwnerOfflineDrafts::is_empty)
        {
            self.by_owner.remove(owner);
            if self.active_owner.as_deref() == Some(owner) {
                self.active_owner = self.by_owner.keys().next().cloned();
            }
        }
    }

    pub(super) fn clear_owner_if_empty(&mut self) {
        self.by_owner.retain(|_, bucket| !bucket.is_empty());
        if self
            .active_owner
            .as_deref()
            .is_some_and(|owner| !self.by_owner.contains_key(owner))
        {
            self.active_owner = self.by_owner.keys().next().cloned();
        }
    }

    fn record(&mut self, owner: Option<&str>, scope: Scope, draft: OfflineDraft) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        self.note_in_file(Some(owner), &scope, &draft);
        let bucket = self.by_owner.entry(owner.to_owned()).or_default();
        bucket.resend_only.remove(&scope);
        bucket.dirty.insert(scope, draft);
        self.active_owner = Some(owner.to_owned());
    }

    fn record_if_absent(&mut self, owner: Option<&str>, scope: Scope, draft: OfflineDraft) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        let bucket = self.by_owner.entry(owner.to_owned()).or_default();
        bucket.resend_only.remove(&scope);
        bucket.dirty.entry(scope).or_insert(draft);
        self.active_owner = Some(owner.to_owned());
    }

    fn record_resend_only_if_absent(
        &mut self,
        owner: Option<&str>,
        scope: Scope,
        draft: OfflineDraft,
    ) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        let bucket = self.by_owner.entry(owner.to_owned()).or_default();
        if !bucket.dirty.contains_key(&scope) {
            bucket.resend_only.entry(scope).or_insert(draft);
        }
    }

    /// Whether the store may have something for `scope` that nobody has seen: it is not the one
    /// this run began with, or has got a draft there since.
    fn is_new(&self, scope: &Scope) -> bool {
        self.store_is_new || self.came_back.contains(scope)
    }

    /// The next login, of whichever account, has a new store. What it holds then nobody has
    /// seen: the texts that waited to be sent when the old session ended (`matrix::waited`). So
    /// every draft that is kept goes below what the new one has, and takes the place of
    /// nothing there; also those of the drafts file, whenever that is read
    /// ([`Self::with_file`]).
    pub(super) fn a_new_store_comes(&mut self) {
        self.store_is_new = true;
        self.came_back.clear();
        self.note_heard = None;
        for store in self.new_stores.values_mut() {
            store.told.clear();
        }
        self.goes_below(|_| true);
    }

    /// The store there is has got a draft for each of `places`, by the same way: so it is there
    /// as with a new one.
    fn drafts_came_back(&mut self, places: Vec<Scope>) {
        for store in self.new_stores.values_mut() {
            store.told.retain(|scope| !places.contains(scope));
        }
        self.goes_below(|scope| places.contains(scope));
        self.came_back.extend(places);
    }

    /// What is kept for the conversations `of` goes below what the store has for them.
    fn goes_below(&mut self, of: impl Fn(&Scope) -> bool) {
        // (A run that is killed leaves the file as it is, and the next one goes by it.)
        let outdated = |(scope, draft): (&Scope, &OfflineDraft)| of(scope) && !draft.below_stored;
        self.file_changed |= self.file_waits.iter().any(outdated);
        let kept = self.by_owner.values_mut();
        let kept = kept.flat_map(|bucket| [&mut bucket.dirty, &mut bucket.resend_only]);
        for drafts in kept.chain([&mut self.file_waits]) {
            for (_, draft) in drafts.iter_mut().filter(|(scope, _)| of(scope)) {
                draft.below_stored = true;
            }
        }
    }

    /// The new store of `owner` told `text` for `scope`, which this run has not written there
    /// since it was told the last time. `here`: the draft of `scope` without that.
    fn told_by_new_store(&mut self, owner: Option<&str>, scope: &Scope, text: &str, here: &str) {
        let Some(owner) = owner.filter(|_| self.is_new(scope)) else {
            return;
        };
        let store = self.new_stores.entry(owner.to_owned()).or_default();
        if !store.told.insert(scope.clone()) {
            return;
        }
        // (After its session was confirmed again it tells with it what this run put below.)
        let kept = self.first_told.get(scope).filter(|kept| !kept.is_empty());
        let without = kept.and_then(|kept| text.strip_suffix(kept.as_str())?.strip_suffix("\n\n"));
        let part = without.unwrap_or(text);
        let held = store.held.entry(scope.clone()).or_default();
        // What an older one held is the draft's as long as the user has it. Then this run has put
        // it into this one, and `part` is without it. What they have sent, deleted or changed
        // since is no draft any more.
        match holds(here, held) {
            true => *held = above(part, held),
            false => part.clone_into(held),
        }
    }

    /// What the new stores of `owner` held of their own for `scope`, as far as they told it.
    fn held_by_new_stores(&self, owner: &str, scope: &Scope) -> &str {
        let store = self.new_stores.get(owner);
        store
            .and_then(|store| store.held.get(scope))
            .map_or("", String::as_str)
    }

    /// The draft of `scope` as it is if nobody has touched it: what the new stores held, above
    /// what the first one did.
    fn as_told(&self, owner: &str, scope: &Scope) -> String {
        let held = self.held_by_new_stores(owner, scope);
        let first = self.first_told.get(scope).map_or("", String::as_str);
        match holds(held, first) {
            true => held.to_owned(),
            false => above(held, first),
        }
    }

    /// Whether `text`, the draft of `scope`, is one that was told, and nobody has touched it.
    fn is_as_told(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let first = self.first_told.get(scope);
        first.is_some_and(|first| first == text)
            || !text.is_empty()
                && (self.held_by_new_stores(owner, scope) == text
                    || self.as_told(owner, scope) == text)
    }

    /// `text`, which the drafts file has for `scope`, with what stays of `untouched`, the draft
    /// there that nobody has touched. `below_stored`: what the file says, which speaks of the
    /// store of its time. Of a draft that new stores had a part in, only what this run kept from
    /// that one gives way.
    fn with_file(
        &self,
        owner: &str,
        scope: &Scope,
        untouched: &str,
        text: String,
        below_stored: bool,
    ) -> String {
        let held = self.held_by_new_stores(owner, scope);
        // (The same words can have waited to be sent.)
        let joined = |stays: &str| match holds(stays, &text) {
            true => stays.to_owned(),
            false => above(stays, &text),
        };
        if below_stored {
            return joined(untouched);
        }
        if held.is_empty() {
            return text;
        }
        // (Where the first one told none, the first that was told is a new one's.)
        let first = self.first_told.get(scope).map_or("", String::as_str);
        let stays = match untouched.strip_suffix(first) {
            Some("") if !holds(held, first) => "",
            Some(above) if !first.is_empty() && !holds(held, first) => {
                above.strip_suffix("\n\n").unwrap_or(untouched)
            }
            _ => untouched,
        };
        joined(stays)
    }

    /// Whether `text` cannot take the place of what the store has for `scope`: it is a new one,
    /// and holds what this run was not told, or what is not in `text`.
    fn stays_below(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let told = |store: &NewStore| store.told.contains(scope);
        let held = self.held_by_new_stores(owner, scope);
        self.is_new(scope)
            && (!self.new_stores.get(owner).is_some_and(told)
                || !held.is_empty() && !holds(text, held))
    }

    /// The store of `owner` is gone with its session: what was thought to be in it is to be
    /// kept like what never got there, and there is nothing left in it to delete.
    fn store_is_gone(&mut self, owner: &str) {
        if let Some(bucket) = self.by_owner.get_mut(owner) {
            for (scope, draft) in std::mem::take(&mut bucket.resend_only) {
                bucket.dirty.entry(scope).or_insert(draft);
            }
            bucket.dirty.retain(|_, draft| !draft.text.is_empty());
        }
        self.prune_owner(owner);
        if self.is_file_applied_for(owner) {
            let waits = self.file_waits.iter();
            let deleted = waits.filter(|(_, draft)| draft.text.is_empty());
            let deleted: Vec<Scope> = deleted.map(|(scope, _)| scope.clone()).collect();
            for scope in &deleted {
                self.no_wait_for(scope);
            }
        }
    }

    /// The draft of `scope` that is kept for the next worker of `owner`.
    fn kept(&self, owner: Option<&str>, scope: &Scope) -> Option<&String> {
        let bucket = self.by_owner.get(owner?)?;
        let draft = bucket.dirty.get(scope);
        let draft = draft.or_else(|| bucket.resend_only.get(scope));
        draft.map(|draft| &draft.text)
    }

    fn remove_scope_for(&mut self, owner: Option<&str>, scope: &Scope) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        if let Some(bucket) = self.by_owner.get_mut(owner) {
            bucket.dirty.remove(scope);
            bucket.resend_only.remove(scope);
        }
        self.prune_owner(owner);
    }

    fn dirty_contains(&self, owner: Option<&str>, scope: &Scope) -> bool {
        owner
            .and_then(|o| self.by_owner.get(o))
            .is_some_and(|b| b.dirty.contains_key(scope))
    }

    /// Whether a draft of `scope` is kept until its room is listed.
    fn waits_for_room(&self, owner: Option<&str>, scope: &Scope) -> bool {
        owner
            .and_then(|o| self.by_owner.get(o))
            .is_some_and(|b| b.pending_restore.contains_key(scope))
    }

    fn total_dirty(&self) -> usize {
        self.by_owner.values().map(|b| b.dirty.len()).sum()
    }

    /// The account a quit writes `pending-drafts.json` for: the logged-in one, else the
    /// last that recorded drafts, else any, of those with drafts to write.
    fn quit_owner(&self, user_id: Option<&str>) -> Option<String> {
        let file_waits = |owner: &str| {
            !self.file_waits.is_empty() && self.applied_file_owner.as_deref() == Some(owner)
        };
        let has_dirty = |owner: &str| {
            self.by_owner
                .get(owner)
                .is_some_and(|bucket| !bucket.dirty.is_empty())
                || file_waits(owner)
        };
        user_id
            .filter(|owner| has_dirty(owner))
            .or_else(|| {
                self.active_owner
                    .as_deref()
                    .filter(|owner| has_dirty(owner))
            })
            .or_else(|| {
                self.by_owner
                    .iter()
                    .find(|(_, bucket)| !bucket.dirty.is_empty())
                    .map(|(owner, _)| owner.as_str())
            })
            .or_else(|| {
                self.applied_file_owner
                    .as_deref()
                    .filter(|owner| file_waits(owner))
            })
            .map(str::to_owned)
    }
}

/// How long nothing must be typed before the draft is saved, so that a crash, a kill
/// or a closed tab loses little: at most what was typed in the last second. (A write
/// to the store costs little next to that; it was 3 s.)
pub(super) const IDLE: Duration = Duration::from_secs(1);

/// So long after the last change in the shell's own text field ([`InputEvent::Edit`]) a stored
/// draft stays away from what is written there ([`App::draft_told`]). A phone's keyboard
/// corrects a word by its place in the text, which it knows from a moment before: a text put
/// above just then would be written over. Longer than anybody pauses between two keys, and
/// shorter than [`IDLE`].
const TYPING_PAUSE: Duration = Duration::from_millis(700);

/// How often the user is told at most that a draft could not be stored (it is tried
/// again after each pause meanwhile).
const TELL_UNSAVED_AGAIN: Duration = Duration::from_secs(60);

/// A draft the store refused is written again after this many idle pauses (5 s, 15 s,
/// then every minute), counted from its last refusal: a store that keeps failing (a
/// full disk, a used-up quota) is not asked every second. A change to the draft starts
/// again from the first.
const RETRY_PAUSES: [u32; 3] = [5, 15, 60];

/// Window before a crash or session restart during which a sent `SaveDraft` might not
/// have finished reaching the SQLite store yet and is therefore included in
/// `pending-drafts.json` if the user quits while down. Older `SaveDraft`s from earlier
/// in the session are only kept in memory for reconnect re-sync, never written in plain
/// text on quit.
const RECENT_SAVE_DRAFT_WINDOW: Duration = Duration::from_secs(10);

/// A saved draft and its mention marks kept aside while a `/command` stays in the
/// composer.
#[derive(Clone, Default)]
struct AsideDraft {
    text: String,
    marks: Vec<crate::complete::MentionMark>,
}

/// A stored draft that came into the open conversation by itself.
struct Unseen {
    scope: Scope,
    text: String,
    /// So much of it, from the top, is what the store held as this session began. The rest,
    /// or all of it, comes from elsewhere: the drafts file, or what the user wrote before.
    stored: usize,
    /// Since when it is in the composer, for the user to see. `None` while it is behind a
    /// command or an edit.
    shown: Option<Instant>,
    /// It is a reply that was being written, and what is below it was begun elsewhere
    /// ([`App::go_on_in_chat`]): that does not go as the reply in its place.
    reply: bool,
}

impl Unseen {
    /// What is unseen in `scope` after `text` came above what was (`below`). `stored`: so many
    /// bytes of it are the store's; `None` for a text of the user's own, which is unseen only
    /// above something that is. A text that was there already was not `put_in` once more: what
    /// was unseen still is, and no more than that.
    fn with_above(
        below: Option<Self>,
        scope: &Scope,
        text: &str,
        put_in: bool,
        stored: Option<usize>,
    ) -> Option<Self> {
        if !put_in || (stored.is_none() && below.is_none()) {
            return below;
        }
        let (below, reply) = below.map(|it| (it.text, it.reply)).unwrap_or_default();
        Some(Self {
            scope: scope.clone(),
            text: above(text, &below),
            stored: stored.unwrap_or_default(),
            shown: None,
            reply,
        })
    }
}

/// What Enter does with a stored draft that has just come ([`App::hold_unseen_draft`]).
pub(super) enum Hold {
    /// There is none: what is in the composer goes.
    Nothing,
    /// It was put aside: what the user wrote goes alone.
    Draft(Box<BeforeEnter>),
    /// Nothing goes: there is only the draft, or files whose caption it would be, or it is
    /// what the reply under way says.
    Enter,
}

/// The composer as it was before a stored draft was put aside for Enter.
pub(super) struct BeforeEnter {
    scope: Scope,
    text: String,
    cursor: usize,
    marks: Vec<crate::complete::MentionMark>,
    aside: Option<AsideDraft>,
}

/// A send handed to the worker whose text was the draft of its conversation: a new
/// message (its number is the [`MatrixCmd::Send`]'s), the caption of files (that of
/// the [`MatrixCmd::SendFiles`]) or that of a big file the browser uploads around the
/// send queue (the upload's number, `app::big_upload`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Hand {
    Text(u64),
    Files(u64),
    Big(u64),
}

/// What such a send took from the composer, to give it back if it never reaches the
/// send queue.
struct Handed {
    scope: Scope,
    text: String,
    /// When it was handed, among the others: their texts are stored in that order.
    order: u64,
}

/// Hand-written: what was written stays out of logs.
impl std::fmt::Debug for Handed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handed({} bytes)", self.text.len())
    }
}

/// Where a text given back went (`App::put_text_back`).
enum Back {
    /// Nowhere, nor is anything said: the account logged out.
    Dropped,
    /// Its room was left.
    Nowhere,
    /// Into the open conversation.
    Composer,
    /// Into the draft of a conversation not open.
    Waiting,
}

#[derive(Default)]
pub struct Drafts {
    /// What the store holds per conversation, as far as known: what the worker
    /// reported, or what it was last told to save.
    stored: HashMap<Scope, String>,
    /// The open conversation and its draft as last looked at, to notice changes.
    seen: Option<(Scope, String)>,
    /// The draft changed since that conversation was opened.
    touched: bool,
    /// When the draft last changed, if that has not been dealt with yet.
    changed: Option<Instant>,
    /// The conversations whose stored draft came here, or gave way to a newer one that
    /// was written with it in view. For all others the store may hold one nobody has seen
    /// yet, and what is written there goes below it (`MatrixCmd::SaveDraft`). Stays over
    /// a restart of the worker, which tells every draft again: what is here is newer.
    told: HashSet<Scope>,
    /// When the composer's text was last changed in the shell's own field.
    edited: Option<Instant>,
    /// Stored drafts the worker told while the user was typing there, in this order: they
    /// come at the next pause ([`App::hear_late_drafts`]), as if they were told then.
    late: Vec<(Scope, String)>,
    /// The stored draft that came into the open conversation last, until the user has
    /// had a look at it.
    unseen: Option<Unseen>,
    /// The same of conversations that were left while it waited for a command there: opened
    /// again, they do not show it either.
    unseen_elsewhere: HashMap<Scope, Unseen>,
    /// Saved drafts (with their mention marks) kept aside while a `/command` is still in
    /// the composer, so running, cancelling, or turning the command into plain text puts
    /// the draft back untouched.
    aside: HashMap<Scope, AsideDraft>,
    /// Sends whose text was the draft of their conversation, handed to the worker and
    /// not answered yet. Until the send queue holds such a message its text is still
    /// that draft: the store keeps it (a crash or a kill meanwhile loses nothing), and
    /// it comes back to its conversation if the message never gets there.
    handed: HashMap<Hand, Handed>,
    /// Messages numbered so far; kept by `clear`, so that an answer from before a logout
    /// is never taken for that of a new message.
    sends: u64,
    /// Texts handed so far (`Handed::order`).
    hands: u64,
    /// Conversations whose draft the store refused, and when: written again after a
    /// pause, whatever the UI thinks is stored.
    unsaved: HashMap<Scope, Instant>,
    /// How often in a row the store refused a conversation's draft since it last
    /// changed: the pause before the next try grows with it (`RETRY_PAUSES`).
    refusals: HashMap<Scope, usize>,
    /// When the user was last told that a draft could not be stored.
    told_unsaved: Option<Instant>,
    /// Messages not sent that were discarded lately (their text put back), until the
    /// timeline shows them gone: another Del on one puts nothing back again.
    discarded: VecDeque<ItemRef>,
    /// Scopes for which this session sent `MatrixCmd::SaveDraft` and when (as opposed to
    /// drafts merely reported from the store). Moved into offline storage on crash or
    /// session restart backoff so a dropped `SaveDraft` is re-sent once logged in again.
    sent_by_us: HashMap<Scope, Instant>,
}

/// Hand-written: drafts are what was typed, kept under the ids of rooms and threads.
impl std::fmt::Debug for Drafts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drafts")
            .field("stored", &self.stored.len())
            .field("seen", &self.seen.is_some())
            .field("touched", &self.touched)
            .field("changed", &self.changed.is_some())
            .field("told", &self.told.len())
            .field("edited", &self.edited.is_some())
            .field("late", &self.late.len())
            .field("unseen", &self.unseen.is_some())
            .field("unseen_elsewhere", &self.unseen_elsewhere.len())
            .field("aside", &self.aside.len())
            .field("handed", &self.handed)
            .field("sends", &self.sends)
            .field("hands", &self.hands)
            .field("unsaved", &self.unsaved.len())
            .field("refusals", &self.refusals.len())
            .field("told_unsaved", &self.told_unsaved.is_some())
            .field("discarded", &self.discarded.len())
            .field("sent_by_us", &self.sent_by_us.len())
            .finish()
    }
}

impl Drafts {
    /// Forgets everything (a logout), keeping the count of messages.
    pub(super) fn clear(&mut self) {
        let sends = self.sends;
        *self = Self::default();
        self.sends = sends;
    }

    /// The number for the next new message.
    pub(super) fn next_send(&mut self) -> u64 {
        self.sends += 1;
        self.sends
    }

    /// Since when the user could have seen the stored draft that came by itself, and when they
    /// last typed in the shell's own field.
    #[cfg(test)]
    pub(super) fn unseen_shown_and_edited(&mut self) -> impl Iterator<Item = &mut Instant> {
        let shown = self.unseen.as_mut().and_then(|it| it.shown.as_mut());
        shown.into_iter().chain(self.edited.as_mut())
    }

    /// The composer's text was changed in the shell's own field.
    pub(super) fn edited_now(&mut self) {
        self.edited = Some(Instant::now());
    }

    /// The number of the message handed to the worker last.
    #[cfg(test)]
    pub(super) fn last_send(&self) -> u64 {
        self.sends
    }

    /// A message, or files with a caption, handed to the worker and not answered yet:
    /// leaving now could lose the text, or bring it back at the next start although it
    /// was sent. (The caption of a big upload waits for the upload, which a page closed
    /// ends anyway.)
    pub(crate) fn texts_out(&self) -> bool {
        self.handed
            .keys()
            .any(|hand| matches!(hand, Hand::Text(_) | Hand::Files(_)))
    }

    /// Whether what `hand` stands for is with the worker.
    pub(super) fn is_out(&self, hand: Hand) -> bool {
        self.handed.contains_key(&hand)
    }

    /// Takes the messages and files' captions out: the text of each conversation's, in
    /// the order it was written. The captions of big uploads stay.
    fn take_sends_out(&mut self) -> Vec<(Scope, String)> {
        let mut out: Vec<(Hand, u64)> = self
            .handed
            .iter()
            .filter(|(hand, _)| matches!(hand, Hand::Text(_) | Hand::Files(_)))
            .map(|(hand, handed)| (*hand, handed.order))
            .collect();
        out.sort_unstable_by_key(|(_, order)| *order);
        let mut texts: Vec<(Scope, String)> = Vec::new();
        for (hand, _) in out {
            let Some(Handed { scope, text, .. }) = self.handed.remove(&hand) else {
                continue;
            };
            match texts.iter_mut().find(|(kept, _)| *kept == scope) {
                Some((_, kept)) => {
                    kept.push_str("\n\n");
                    kept.push_str(&text);
                }
                None => texts.push((scope, text)),
            }
        }
        texts
    }

    /// The text of the sends from `scope` that are out, which the store is to keep
    /// until the send queue holds them, in the order it was written (whatever sent it).
    /// `None` if none is out.
    fn held_text(&self, scope: &Scope) -> Option<String> {
        let mut held: Vec<&Handed> = self
            .handed
            .values()
            .filter(|handed| handed.scope == *scope)
            .collect();
        held.sort_by_key(|handed| handed.order);
        let texts: Vec<&str> = held
            .into_iter()
            .map(|handed| handed.text.as_str())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// What the store is to hold for `scope`, whose unsent text is `text`: while sends
    /// from there are out, their text first (it was written first), then `text`. Every
    /// write of a draft stores this, so that none leaves out what another kept: the
    /// caption of a big upload stays stored while the user writes on, and a message sent
    /// meanwhile stays only until the send queue holds it.
    fn to_store(&self, scope: &Scope, text: String) -> String {
        match self.held_text(scope) {
            Some(held) if text.is_empty() => held,
            Some(held) => format!("{held}\n\n{text}"),
            None => text,
        }
    }

    /// The message `item` is discarded: whether for the first time (its text is put
    /// back then, and only then). The last few are remembered: the timeline shows one
    /// gone well before that many more are discarded.
    pub(super) fn discard_once(&mut self, item: &ItemRef) -> bool {
        const REMEMBERED: usize = 64;
        if self.discarded.contains(item) {
            return false;
        }
        if self.discarded.len() >= REMEMBERED {
            self.discarded.pop_front();
        }
        self.discarded.push_back(item.clone());
        true
    }
}

/// `upper`, which was written first, above `lower`.
pub(super) fn above(upper: &str, lower: &str) -> String {
    if upper.trim().is_empty() {
        lower.to_owned()
    } else if lower.trim().is_empty() {
        upper.to_owned()
    } else {
        format!("{upper}\n\n{lower}")
    }
}

/// Whether `text` is a slash command (excluding `//...`, which sends a literal `/`) and
/// nothing else: not one with a text below it.
pub(super) fn is_slash_command(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !crate::upload::has_text_below(trimmed)
}

/// Whether `text` starts with `/` (either a slash command or a `//` literal-slash escape,
/// both of which only work at the start of the message and keep any aside draft aside
/// until sent or cancelled).
pub(super) fn starts_with_slash(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

impl App {
    /// The conversation whose draft is kept: the open room or thread, with an account
    /// (the demo stores nothing). Works even while the live worker is restarting/stopped
    /// so edits made during an outage are tracked for reconnect or quit persistence.
    fn draft_scope(&self) -> Option<Scope> {
        if self.is_demo() || self.logged_out {
            return None;
        }
        if self.room()?.is_pending() {
            return None;
        }
        self.attach_scope()
    }

    /// The unsent new message of the open conversation, as it is to be stored.
    pub(super) fn draft_text(&self, scope: &Scope) -> String {
        // An edit is not a draft; what was put aside for it is.
        let text = match self.compose_mode {
            ComposeMode::Edit(_) => self.edit_stash.as_deref().unwrap_or_default(),
            ComposeMode::Normal | ComposeMode::Reply(_) => self.composer.text(),
        };
        self.with_waiting(scope, text)
    }

    /// The draft that waits in `scope` until the command written there is done, whatever is
    /// in the message box by now: what is aside for it, with the caption of an `/upload`
    /// below. Empty if there is none.
    fn waits_in(&self, scope: &Scope) -> String {
        let aside = self.drafts.aside.get(scope);
        let aside = aside.map_or("", |aside| aside.text.as_str());
        above(aside, self.attach.stashed(scope))
    }

    /// `text`, the unsent text of `scope`, as it is to be stored: below what waits there,
    /// which is never dropped. A command alone is no draft beside that (and an `/upload` is
    /// none in any case); one with a text below it is. Also for a conversation that is not
    /// the open one: what waits stays with it.
    pub(super) fn with_waiting(&self, scope: &Scope, text: &str) -> String {
        let waits = self.waits_in(scope);
        let alone = !waits.trim().is_empty() && is_slash_command(text);
        if alone
            || crate::upload::command_argument(text).is_some()
            || text.trim().is_empty()
            || text.trim() == waits.trim()
        {
            waits
        } else {
            above(&waits, text)
        }
    }

    /// Puts `text` (with its `marks`) aside in `scope`, where a command is being written,
    /// above what is aside there already (it was written first).
    pub(super) fn put_aside_above(
        &mut self,
        scope: &Scope,
        text: &str,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        let aside = self.drafts.aside.entry(scope.clone()).or_default();
        if aside.text.trim().is_empty() {
            *aside = AsideDraft {
                text: text.to_owned(),
                marks,
            };
        } else if aside.text.trim() != text.trim() {
            crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, text.len() + 2);
            crate::complete::anchor_marks_in_segment(text, &mut marks, 0);
            marks.append(&mut aside.marks);
            aside.marks = marks;
            aside.text = format!("{text}\n\n{}", aside.text);
        }
    }

    /// The same below what is aside there: it was written later.
    fn put_aside_below(
        &mut self,
        scope: Scope,
        text: String,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        let aside = self.drafts.aside.entry(scope).or_default();
        if aside.text.trim().is_empty() {
            *aside = AsideDraft { text, marks };
        } else if aside.text.trim() != text.trim() {
            crate::complete::anchor_marks_in_segment(&text, &mut marks, aside.text.len() + 2);
            crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, 0);
            aside.marks.append(&mut marks);
            aside.text = format!("{}\n\n{text}", aside.text);
        }
    }

    /// The caption that waits in the open conversation for an `/upload` waits like any other
    /// draft from now on: the command is another one, or none.
    fn put_caption_aside(&mut self) {
        if let Some(scope) = self.attach_scope() {
            let caption = self.attach.take_stashed(&scope);
            if !caption.trim().is_empty() {
                self.put_aside_below(scope, caption, Vec::new());
            }
        }
    }

    /// A text is about to go below what is being written in the open conversation. If that is
    /// a command, the draft that waits for it comes above it: all is one text from now on,
    /// and stored as one.
    fn end_command(&mut self) {
        let Some(scope) = self.attach_scope() else {
            return;
        };
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        let front = match editing {
            true => self.edit_stash.clone().unwrap_or_default(),
            false => self.composer.text().to_owned(),
        };
        let caption = self.attach.take_stashed(&scope);
        if !editing {
            if !caption.trim().is_empty() {
                self.merge_draft_with_marks(&caption, Vec::new());
            }
            self.restore_aside_draft();
            return;
        }
        let mut aside = self.drafts.aside.remove(&scope).unwrap_or_default();
        let upper = above(&aside.text, &caption);
        if upper.trim().is_empty() {
            return;
        }
        self.anchor_edit_stash_marks(&front, upper.len() + 2);
        crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, 0);
        self.add_edit_stash_marks(aside.marks);
        self.edit_stash = Some(above(&upper, &front));
    }

    /// Whether a text that comes back to `scope`, where `front` is being written, waits for
    /// that: it is a command. With a text below it ([`Self::go_on_in_chat`]) it is a draft
    /// like any other, unless a draft is aside for it: then the user goes on writing it.
    pub(super) fn waits_for(&self, scope: &Scope, front: &str) -> bool {
        starts_with_slash(front)
            && (!crate::upload::has_text_below(front)
                || front.trim_start().starts_with("//")
                || self.drafts.aside.contains_key(scope))
    }

    /// Whether a draft is kept aside in `scope` for a command.
    pub(super) fn has_aside(&self, scope: &Scope) -> bool {
        self.drafts.aside.contains_key(scope)
    }

    /// Whether a text that comes back to `scope`, where `front` is being written, joins the
    /// caption that waits there for an `/upload` command. If a draft is aside there it goes
    /// above that: what is aside comes back above the caption.
    pub(super) fn takes_caption(&self, scope: &Scope, front: &str) -> bool {
        crate::upload::command_argument(front).is_some() && !self.drafts.aside.contains_key(scope)
    }

    /// The first message to somebody, begun while the chat was being made: it goes into the
    /// message box of that chat, which is open now, with the caret where it was. Unsent, and
    /// after what waits there. False if the box holds a message that is being changed: the
    /// new one waits behind that, and nothing of it is typed into the other.
    pub(super) fn go_on_in_chat(&mut self, text: &str, cursor: usize) -> bool {
        // An Enter too many is no message.
        let text = if text.trim().is_empty() { "" } else { text };
        // What the chat has is looked at first, so that what comes counts as written now.
        self.note_draft();
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        if text.is_empty() {
            return !editing;
        }
        self.end_command();
        if editing {
            let stash = self.edit_stash.take().unwrap_or_default();
            self.edit_stash = Some(if stash.trim().is_empty() {
                text.to_owned()
            } else {
                // The user sees the two together only after the change, as below.
                self.anchor_edit_stash_marks(&stash, 0);
                let both = format!("{stash}\n\n{text}");
                self.drafts.unseen = self.draft_scope().map(|scope| Unseen {
                    scope,
                    text: stash,
                    stored: 0,
                    shown: None,
                    reply: false,
                });
                both
            });
            self.show_toast("Your new message waits until the change is done");
        } else {
            let scope = self.attach_scope();
            if let Some((room_id, _)) = &scope {
                self.save_room_marks(room_id);
            }
            let draft = self.composer.take();
            self.clear_completion_marks();
            self.composer.set_text_with_cursor(text, cursor);
            if let Some(scope) = scope {
                // (One in the store may be on its way: `on_stored_draft`.)
                if !draft.trim().is_empty() {
                    // (Taken first: what is begun may start with the same words.)
                    let before = self.drafts.unseen.take();
                    let before =
                        before.filter(|it| it.scope == scope && draft.starts_with(&it.text));
                    let as_stored = self.drafts.stored.get(&scope) == Some(&draft)
                        && !self.drafts.sent_by_us.contains_key(&scope);
                    let (stored, reply) = match before {
                        Some(unseen) => (unseen.stored, unseen.reply),
                        None if as_stored => (draft.len(), false),
                        None => (0, false),
                    };
                    self.merge_saved_draft(&scope, &draft, true);
                    if let Some(unseen) = &mut self.drafts.unseen {
                        let replies = matches!(self.compose_mode, ComposeMode::Reply(_));
                        unseen.reply = reply || replies;
                        unseen.stored = stored;
                    }
                }
            }
            self.sync_completion();
        }
        self.note_draft();
        self.dirty = true;
        !editing
    }

    /// Prepends `draft` (with `draft_marks`) above the current composer text, preserving
    /// cursor position, anchoring each segment's marks strictly inside its own text, and
    /// explaining via a toast.
    fn merge_draft_with_marks(
        &mut self,
        draft: &str,
        mut draft_marks: Vec<crate::complete::MentionMark>,
    ) {
        if draft.is_empty() {
            return;
        }
        if self.composer.text().trim() == draft.trim() {
            if self.complete.marks.is_empty() && !draft_marks.is_empty() {
                crate::complete::anchor_marks_in_segment(self.composer.text(), &mut draft_marks, 0);
                self.complete.marks = draft_marks;
            }
            return;
        }
        let typed = self.composer.text().to_owned();
        let old_cursor = self.composer.cursor();
        let offset = draft.len() + 2;
        let mut typed_marks = std::mem::take(&mut self.complete.marks);
        crate::complete::anchor_marks_in_segment(&typed, &mut typed_marks, offset);
        crate::complete::anchor_marks_in_segment(draft, &mut draft_marks, 0);
        draft_marks.extend(typed_marks);
        self.complete.marks = draft_marks;
        self.complete.close_popup();
        self.composer
            .set_text_with_cursor(&format!("{draft}\n\n{typed}"), offset + old_cursor);
        self.sync_completion();
        self.show_toast("Restored saved draft above your text");
    }

    /// Puts the saved `draft` of `scope`, the open conversation, where its draft is: into
    /// the composer, above what was typed meanwhile, or behind the edit or the command that
    /// is under way there, which it comes back after. The user has not seen it yet
    /// ([`Self::hold_unseen_draft`]).
    pub(super) fn merge_saved_draft(
        &mut self,
        scope: &Scope,
        draft: &str,
        restore_room_marks: bool,
    ) {
        if draft.trim().is_empty() {
            return;
        }
        let draft_marks = if restore_room_marks {
            self.take_room_marks(&scope.0)
        } else {
            Vec::new()
        };
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        let front = match editing {
            true => self.edit_stash.as_deref().unwrap_or_default(),
            false => self.composer.text(),
        };
        if front.trim() == draft.trim() {
            if !editing && self.complete.marks.is_empty() && !draft_marks.is_empty() {
                let mut marks = draft_marks;
                crate::complete::anchor_marks_in_segment(self.composer.text(), &mut marks, 0);
                self.complete.marks = marks;
            }
            return;
        }
        let said = if front.trim().is_empty() {
            None
        } else if self.takes_caption(scope, front) && !self.attach.stashed(scope).trim().is_empty()
        {
            Some("Saved draft added to the waiting caption")
        } else if self.waits_for(scope, front) {
            Some("Saved draft kept aside while you finish the command")
        } else {
            Some("Restored saved draft above your text")
        };
        self.put_unseen_above(scope, draft, draft_marks, true);
        if let Some(said) = said {
            self.show_toast(said);
        }
    }

    /// Puts `text` (with its `marks`) back in the open conversation `scope`
    /// ([`Self::put_back_open`]). What came just before, and that it goes right above, was
    /// not seen yet, and is no more now; nor is `text`, if it is `new` to the user. (A text of
    /// their own that comes back above nothing unseen goes with what is below it.)
    fn put_unseen_above(
        &mut self,
        scope: &Scope,
        text: &str,
        marks: Vec<crate::complete::MentionMark>,
        new: bool,
    ) {
        let front = match (&self.compose_mode, &self.edit_stash) {
            (ComposeMode::Edit(_), Some(stash)) => stash,
            _ => self.composer.text(),
        };
        // (Behind a command it goes above what waits there, not above the command.)
        let behind = self.takes_caption(scope, front) || self.waits_for(scope, front);
        let below = self.drafts.unseen.take();
        let below = below.filter(|unseen| unseen.scope == *scope);
        let below = below.filter(|unseen| match behind {
            true => self.waits_behind(scope, &unseen.text),
            false => self.draft_text(scope).starts_with(&unseen.text),
        });
        let before = self.draft_text(scope);
        self.put_back_open(scope, text, marks);
        let put_in = self.draft_text(scope) != before;
        self.drafts.unseen = Unseen::with_above(below, scope, text, put_in, new.then_some(0));
        self.note_unseen_draft();
    }

    /// Before an input is dealt with: whether the user has seen by now the stored draft that
    /// came into the composer by itself.
    pub(super) fn look_at_unseen_draft(&mut self, input: Input) {
        self.note_unseen_draft();
        if let Some(Unseen {
            shown: Some(shown), ..
        }) = self.drafts.unseen
            && self.has_looked(shown, input)
        {
            self.drafts.unseen = None;
        }
    }

    /// Notes since when the stored draft that came by itself is in the composer. Once its
    /// conversation was left it is a draft like any other, seen when that is opened again;
    /// unless it waits for a command there.
    fn note_unseen_draft(&mut self) {
        if self.drafts.unseen.is_none() && self.drafts.unseen_elsewhere.is_empty() {
            return;
        }
        let open = self.draft_scope();
        let left = self.drafts.unseen.as_ref();
        if left.is_some_and(|unseen| open.as_ref() != Some(&unseen.scope))
            && let Some(unseen) = self.drafts.unseen.take()
            && self.waits_behind(&unseen.scope, &unseen.text)
        {
            self.drafts
                .unseen_elsewhere
                .insert(unseen.scope.clone(), unseen);
        }
        if self.drafts.unseen.is_none()
            && let Some(open) = &open
        {
            self.drafts.unseen = self.drafts.unseen_elsewhere.remove(open);
        }
        let there = self.unseen_draft_in_composer().is_some();
        let behind = matches!(self.compose_mode, ComposeMode::Edit(_))
            || matches!(&self.drafts.unseen, Some(it) if self.waits_behind(&it.scope, &it.text));
        if !there && !behind {
            // The user has changed it. (What they write next may begin with the same words.)
            self.drafts.unseen = None;
        }
        if let Some(unseen) = &mut self.drafts.unseen {
            unseen.shown = there.then(|| unseen.shown.unwrap_or_else(Instant::now));
        }
    }

    /// Puts `text` into `scope`, which is not the open conversation
    /// ([`Self::put_back_waiting`]), and returns the draft there. It came by itself: if it
    /// waits for a command there, opening that does not show it. `stored`: so many bytes of it
    /// are the store's; `None` for a text of the user's own that comes back, which is unseen
    /// only above something that is.
    fn put_unseen_elsewhere(&mut self, scope: &Scope, text: &str, stored: Option<usize>) -> String {
        // (The conversation may have been left just now.)
        self.note_unseen_draft();
        let before = self.waiting_draft(scope).unwrap_or_default();
        let now = self.put_back_waiting(scope.0.clone(), scope.1.clone(), text);
        let below = self.drafts.unseen_elsewhere.remove(scope);
        let unseen = Unseen::with_above(below, scope, text, now != before, stored);
        if let Some(unseen) = unseen
            && self.waits_behind(scope, &unseen.text)
        {
            self.drafts.unseen_elsewhere.insert(scope.clone(), unseen);
        }
        now
    }

    /// Whether `text` is what waits first for a command in `scope`.
    fn waits_behind(&self, scope: &Scope, text: &str) -> bool {
        let aside = self.drafts.aside.get(scope);
        aside.is_some_and(|aside| aside.text.starts_with(text))
            || self.attach.stashed(scope).starts_with(text)
    }

    /// The stored draft that came into the composer by itself, if the user has not had a
    /// look at it yet ([`Self::look_at_unseen_draft`]). `None` while it is behind a command
    /// or an edit, and once it was changed.
    pub(super) fn unseen_draft_in_composer(&self) -> Option<&str> {
        let Unseen { scope, text, .. } = self.drafts.unseen.as_ref()?;
        let there = self.draft_scope().as_ref() == Some(scope)
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && self.composer.text().starts_with(text);
        there.then_some(text)
    }

    /// The same draft where it waits for an `/upload` command that is in the composer: so much
    /// of what waits, from the top.
    pub(super) fn unseen_draft_in_caption(&self) -> Option<&str> {
        let Unseen { scope, text, .. } = self.drafts.unseen.as_ref()?;
        let there = self.draft_scope().as_ref() == Some(scope)
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && self.takes_caption(scope, self.composer.text())
            && self.attach.stashed(scope).starts_with(text);
        there.then_some(text)
    }

    /// Nothing went out, as the user may not have seen all of it: once more, please. On a
    /// phone it is the button beside the message box that sends (Enter there may begin a line),
    /// else the key that is bound to it, where one is.
    pub(super) fn ask_to_send_again(&mut self, what: &str) {
        let key = self.keymap.label_in(Context::Composer, Action::Send);
        let press = match (self.key_bar, key) {
            (true, _) => format!("Tap {} again", crate::ui::composer::SEND_GLYPH),
            (false, Some(key)) => format!("Press {key} again"),
            (false, None) => "Once more".to_owned(),
        };
        self.show_toast(format!("{press} to send {what}"));
        self.notice_asks_again();
    }

    /// Enter: a stored draft that came into the composer while the user typed goes out only
    /// once they had a look at it ([`Self::look_at_unseen_draft`]). Until then what they
    /// wrote below it goes alone, and the draft is back in the composer after that, as
    /// after a command.
    pub(super) fn hold_unseen_draft(&mut self) -> Hold {
        let Some(scope) = self.draft_scope() else {
            return Hold::Nothing;
        };
        let Some(draft) = self.unseen_draft_in_composer().map(str::to_owned) else {
            return Hold::Nothing;
        };
        let text = self.composer.text().to_owned();
        if !self.attachments().is_empty() {
            self.ask_to_send_again("the files");
            return Hold::Enter;
        }
        if text[draft.len()..].trim().is_empty() {
            return Hold::Enter;
        }
        let reply = self.drafts.unseen.as_ref().is_some_and(|it| it.reply);
        if reply && matches!(self.compose_mode, ComposeMode::Reply(_)) {
            self.ask_to_send_again("the reply");
            return Hold::Enter;
        }
        let before = Box::new(BeforeEnter {
            scope: scope.clone(),
            text,
            cursor: self.composer.cursor(),
            marks: self.complete.marks.clone(),
            aside: self.drafts.aside.get(&scope).cloned(),
        });
        let marks = self.take_top_of_composer(draft.len());
        self.put_aside_above(&scope, &draft, marks);
        Hold::Draft(before)
    }

    /// Takes the stored draft at the top of the composer, `len` bytes long, out of it: what
    /// the user wrote below it is left, with the cursor where it was in that. Returns the
    /// marks of the draft's mentions.
    fn take_top_of_composer(&mut self, len: usize) -> Vec<crate::complete::MentionMark> {
        let text = self.composer.text().to_owned();
        let written = text.get(len..).unwrap_or_default();
        let written = written.strip_prefix("\n\n").unwrap_or(written);
        let above = text.len() - written.len();
        let cursor = self.composer.cursor().saturating_sub(above);
        self.composer.set_text_with_cursor(written, cursor);
        let marks = self.take_marks_of_unseen(len);
        for mark in &mut self.complete.marks {
            mark.at = mark.at.and_then(|at| at.checked_sub(above));
        }
        marks
    }

    /// Takes the marks of the mentions that stand in the stored draft at the top of the
    /// composer, `len` bytes long: they stay with it, wherever it goes. Those of what the
    /// user wrote below it are left.
    pub(super) fn take_marks_of_unseen(&mut self, len: usize) -> Vec<crate::complete::MentionMark> {
        let marks = std::mem::take(&mut self.complete.marks);
        let (of_draft, written) = marks
            .into_iter()
            .partition(|mark| mark.at.is_some_and(|at| at < len));
        self.complete.marks = written;
        of_draft
    }

    /// After Enter ([`Self::hold_unseen_draft`]): the message could not go, and the user was
    /// told why. All is as it was before, and nothing more is said. (A command that
    /// could not be run stays alone in the composer, to be put right.)
    pub(super) fn undo_hold(&mut self, before: BeforeEnter) {
        let text = self.composer.text();
        // Whatever was sent or run has brought back what was kept aside for it.
        if self.draft_scope().as_ref() != Some(&before.scope)
            || !self.drafts.aside.contains_key(&before.scope)
            || text.is_empty()
            || is_slash_command(text)
        {
            return;
        }
        match before.aside {
            Some(aside) => self.drafts.aside.insert(before.scope, aside),
            None => self.drafts.aside.remove(&before.scope),
        };
        self.composer
            .set_text_with_cursor(&before.text, before.cursor);
        self.complete.marks = before.marks;
        self.sync_completion();
    }

    /// Puts `text` that came back to the open conversation while an edit is under way
    /// where the draft the edit put aside waits, above it, as a stored draft goes
    /// there: the edit's text in the composer is not touched, and ending the edit brings
    /// both back. Behind an `/upload` command it joins the waiting caption, behind
    /// another command it is kept aside with what is kept there already.
    pub(super) fn merge_into_edit_stash(&mut self, scope: &Scope, text: &str) {
        let stash = self.edit_stash.clone().unwrap_or_default();
        if stash.trim().is_empty() {
            if self.has_aside(scope) {
                // (A command was deleted: what was aside for it is below.)
                self.put_aside_above(scope, text, Vec::new());
            } else {
                self.edit_stash = Some(text.to_owned());
            }
            return;
        }
        if stash.trim() == text.trim() {
            // It is there already.
            return;
        }
        if self.takes_caption(scope, &stash) {
            self.attach
                .merge_stashed_draft(scope.clone(), text.to_owned());
        } else if self.waits_for(scope, &stash) {
            self.put_aside_above(scope, text, Vec::new());
        } else {
            self.anchor_edit_stash_marks(&stash, text.len() + 2);
            self.edit_stash = Some(format!("{text}\n\n{stash}"));
        }
    }

    /// Puts a saved draft (and its marks) kept aside for a carried `/command` back into
    /// the composer: directly if the composer is empty, or merged above any plain text.
    pub(super) fn restore_aside_draft(&mut self) -> bool {
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let Some(aside) = self.drafts.aside.remove(&scope) else {
            return false;
        };
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
        if self.composer.text().trim().is_empty() {
            self.composer.set_text(&aside.text);
            self.complete.marks = aside.marks;
            self.complete.close_popup();
            self.sync_completion();
        } else {
            self.merge_draft_with_marks(&aside.text, aside.marks);
        }
        true
    }

    /// Once a carried `/command` is edited into plain text, puts the draft that waits for it
    /// back into the composer right away, above that, so that it is seen, and leaving,
    /// quitting or sending can never lose it. So with a text below an `/upload`, which is not
    /// run then. Another command takes such a text with it, and one starting with `//` works
    /// only at the start: there the draft stays aside (and `draft_text` has both). Nor does it
    /// come into an emptied composer, where the next Backspace would take it away again.
    pub(super) fn reclaim_aside_if_plain(&mut self) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return;
        }
        if crate::upload::command_argument(self.composer.text()).is_none() {
            self.put_caption_aside();
        }
        let text = self.composer.text();
        let command = starts_with_slash(text) && !crate::upload::is_command_with_text_below(text);
        if !text.trim().is_empty() && !command {
            self.restore_aside_draft();
        }
    }

    /// Esc in the composer: gives up a carried `/command` and restores the aside draft.
    /// A `//` escape is a real message, not a command, so Esc leaves it alone.
    pub(super) fn restore_aside_draft_on_cancel(&mut self) -> bool {
        let text = self.composer.text();
        if !is_slash_command(text) && !text.trim().is_empty() {
            return false;
        }
        if !self
            .attach_scope()
            .as_ref()
            .is_some_and(|scope| self.drafts.aside.contains_key(scope))
        {
            return false;
        }
        self.composer.set_text("");
        self.clear_completion_marks();
        self.restore_aside_draft()
    }

    /// Stashes any non-empty composer draft (and its marks) into `self.drafts.aside`,
    /// sets the composer to `prefix`, focuses `Pane::Composer`, and syncs completion.
    pub(super) fn stash_draft_for_command(&mut self, prefix: &str) {
        self.put_caption_aside();
        let text = self.composer.text();
        if !text.trim().is_empty()
            && let Some(scope) = self.attach_scope()
        {
            if is_slash_command(text) && self.drafts.aside.contains_key(&scope) {
                self.clear_completion_marks();
            } else {
                let text = self.composer.take();
                let marks = std::mem::take(&mut self.complete.marks);
                self.put_aside_below(scope, text, marks);
            }
        } else {
            self.clear_completion_marks();
        }
        self.composer.set_text(prefix);
        self.set_focus(Pane::Composer);
        self.sync_completion();
    }

    /// Looks at the draft again, to know whether and when it changed. Called after
    /// everything the user does, and before the draft is judged.
    pub(super) fn note_draft(&mut self) {
        self.reclaim_aside_if_plain();
        self.note_draft_as_it_is();
    }

    /// `note_draft`, without putting a draft kept aside for a command back into the
    /// composer first.
    fn note_draft_as_it_is(&mut self) {
        self.note_unseen_draft();
        let Some(scope) = self.draft_scope() else {
            self.drafts.seen = None;
            return;
        };
        let text = self.draft_text(&scope);
        match &mut self.drafts.seen {
            Some((seen, last)) if *seen == scope => {
                if *last != text {
                    *last = text;
                    self.drafts.touched = true;
                    self.drafts.changed = Some(Instant::now());
                    // A new draft: the store gets its first try soon again.
                    self.drafts.refusals.remove(&scope);
                }
            }
            // Another conversation: what is in the composer now was not typed just now.
            _ => {
                self.drafts.seen = Some((scope, text));
                self.drafts.touched = false;
                self.drafts.changed = None;
            }
        }
    }

    /// Hands the open conversation's draft to the worker if the store holds something
    /// else. Called before the conversation is left and before quitting.
    pub(super) fn save_draft(&mut self) {
        self.write_draft(false);
    }

    /// Before files go with a caption: the conversation's draft is stored as it is, if
    /// it is not yet. Unlike `save_draft`, a draft kept aside for a command is not put
    /// back into the composer first (it is stored beside the caption all the same): the
    /// caption goes alone, and the draft kept aside comes back once it went, as after a
    /// message (`send_attachments`).
    pub(super) fn save_draft_before_files(&mut self) {
        self.note_draft_as_it_is();
        self.write_noted_draft(false);
    }

    /// Saves the active room or thread draft to the worker immediately if connected and
    /// different from what is known to be stored (called when the browser tab is hidden
    /// or unloading, without waiting for the idle pause).
    pub fn flush_draft(&mut self) {
        if !self.logged_out {
            self.save_draft();
        }
    }

    /// Whether the store holds all that is written and not sent, as far as known: the open
    /// conversation's draft as it was last handed to it, and none that it refused, or that is
    /// kept here until there is a worker again, whatever conversation or account it is of. Never
    /// while the composer has something that is no draft (`draft_text` leaves it out): an
    /// edit, an `/upload`, or a command above a saved draft that is kept aside. The browser
    /// asks before it loads the page again by itself.
    pub fn drafts_stored(&self) -> bool {
        if !self.drafts.unsaved.is_empty() || self.offline_drafts.total_dirty() > 0 {
            return false;
        }
        let written = self.composer.text();
        if matches!(self.compose_mode, ComposeMode::Edit(_))
            || crate::upload::command_argument(written).is_some()
        {
            return false;
        }
        let Some(scope) = self.draft_scope() else {
            return written.trim().is_empty();
        };
        if self.drafts.aside.contains_key(&scope) && is_slash_command(written) {
            return false;
        }
        let text = self.drafts.to_store(&scope, self.draft_text(&scope));
        match self.drafts.stored.get(&scope) {
            Some(stored) => *stored == text,
            None => text.is_empty() && !self.is_kept_otherwise(&scope, &text, false),
        }
    }

    /// After a message was sent: its text is no draft any more. Unlike `save_draft`
    /// this also clears the store where it is not known what that holds of the
    /// conversation's drafts.
    pub(super) fn forget_sent_draft(&mut self) {
        self.write_draft(true);
    }

    /// `unknown_differs`: what to assume where it is not known what the store holds (the
    /// worker went, or it refused the last draft). Normally that it is nothing, so an empty
    /// composer the user did not touch needs no command. An emptied one does.
    fn write_draft(&mut self, unknown_differs: bool) {
        self.note_draft();
        self.write_noted_draft(unknown_differs);
    }

    /// `write_draft`, once the draft was looked at (`note_draft`).
    fn write_noted_draft(&mut self, unknown_differs: bool) {
        let Some(scope) = self.draft_scope() else {
            return;
        };
        let text = self.draft_text(&scope);
        self.drafts.changed = None;
        // What was sent from here stays stored above it until the send queue holds it
        // (`draft_queued`), so that a failure, a crash or a kill meanwhile never loses
        // it, nor what is written meanwhile.
        let text = self.drafts.to_store(&scope, text);
        if !self.is_kept_otherwise(&scope, &text, unknown_differs) {
            return;
        }
        if !self.is_demo() && !self.worker_live() {
            // Track every room/thread draft modified while the worker is down so
            // reconnect flushes all of them and quitting writes them to disk. One the
            // store refused stays marked so.
            self.record_offline(scope, text);
            self.drafts.touched = true;
            return;
        }
        self.drafts.unsaved.remove(&scope);
        self.hand_to_store(scope, text);
    }

    /// Whether the draft of `scope`, as it was last kept, is something else than `text`: for
    /// the next worker, or else by the store, as far as that was told of it. `unknown_differs`
    /// as in [`Self::write_draft`].
    fn is_kept_otherwise(&self, scope: &Scope, text: &str, unknown_differs: bool) -> bool {
        // One the store refused is written again, whatever that is thought to hold.
        if self.drafts.unsaved.contains_key(scope) {
            return true;
        }
        let kept = self.offline_drafts.kept(self.user_id.as_deref(), scope);
        match kept.or_else(|| self.drafts.stored.get(scope)) {
            Some(kept) => kept != text,
            // Nothing is to go below the stored draft, which the user has not seen: it
            // stays, whatever they typed and deleted.
            None if !self.drafts.told.contains(scope) => !text.is_empty(),
            None => !text.is_empty() || unknown_differs || self.drafts.touched,
        }
    }

    /// Keeps `text`, the draft of `scope`, until there is a worker to take it.
    fn record_offline(&mut self, scope: Scope, text: String) {
        let draft = OfflineDraft {
            text,
            below_stored: !self.drafts.told.contains(&scope),
        };
        let owner = self.user_id.as_deref();
        self.offline_drafts.record(owner, scope, draft);
    }

    /// Writes the stored draft of `scope`, which need not be the open one, its unsent
    /// text being `text` (with that of sends from there still out, `Drafts::to_store`).
    fn write_draft_of(&mut self, scope: Scope, text: String) {
        let text = self.drafts.to_store(&scope, text);
        if !self.is_demo() && !self.worker_live() {
            // No worker to take it: kept with the drafts written while it is down, which
            // go to the store once a session is back and to disk at quit.
            self.record_offline(scope, text);
            return;
        }
        self.drafts.unsaved.remove(&scope);
        self.hand_to_store(scope, text);
    }

    /// Has the live worker store `text`, the draft of `scope`.
    fn hand_to_store(&mut self, scope: Scope, text: String) {
        let owner = self.user_id.as_deref();
        self.offline_drafts.remove_scope_for(owner, &scope);
        let draft = OfflineDraft {
            text: text.clone(),
            below_stored: !self.drafts.told.contains(&scope),
        };
        let command = MatrixCmd::SaveDraft {
            room_id: scope.0.clone(),
            tell: self.offline_drafts.note_in_file(owner, &scope, &draft),
            text: draft.text,
            below_stored: draft.below_stored,
        };
        let command = match &scope.1 {
            Some(root) => MatrixCmd::InThread {
                root: root.clone(),
                command: Box::new(command),
            },
            None => command,
        };
        // Not through `send_matrix`: that addresses the open thread.
        if let Some(matrix) = &self.matrix {
            matrix.send(command);
        }
        // Written again after a crash, should the worker have dropped it.
        self.drafts.sent_by_us.insert(scope.clone(), Instant::now());
        self.drafts.stored.insert(scope, text);
    }

    /// The store refused the draft of a conversation: what it holds is not known any
    /// more, and the draft is written again after a pause (`retry_unsaved_drafts`). The
    /// text is where it was all along. The user is told, now and then.
    pub(super) fn on_draft_not_saved(&mut self, room_id: String, thread: Option<String>) {
        if self.logged_out {
            return;
        }
        let scope = (room_id, thread);
        self.drafts.stored.remove(&scope);
        *self.drafts.refusals.entry(scope.clone()).or_default() += 1;
        self.drafts.unsaved.insert(scope, Instant::now());
        let tell = self
            .drafts
            .told_unsaved
            .is_none_or(|at| at.elapsed() >= TELL_UNSAVED_AGAIN);
        if tell {
            self.drafts.told_unsaved = Some(Instant::now());
            self.show_toast(
                "Could not store a draft: it is kept here and tried again, but would not \
                 survive a restart yet",
            );
        }
    }

    /// The store holds a draft it was asked to tell of: one of the drafts file, which is not
    /// needed for it any more.
    pub(super) fn on_draft_saved(&mut self, room_id: String, thread: Option<String>) {
        // (The file may be that of another account, which was logged in before.)
        let file_of = self.offline_drafts.applied_file_owner.as_deref();
        if self.user_id.is_none() || self.user_id.as_deref() == file_of {
            self.offline_drafts.no_wait_for(&(room_id, thread));
        }
    }

    /// Writes again the drafts the store refused, once enough idle pauses (`wait`
    /// each) have passed: more after each refusal in a row (`RETRY_PAUSES`). Those of a
    /// room that is gone are let go.
    fn retry_unsaved_drafts(&mut self, wait: Duration) {
        if self.drafts.unsaved.is_empty() {
            return;
        }
        let open = self.draft_scope();
        let due: Vec<Scope> = self
            .drafts
            .unsaved
            .iter()
            .filter(|(scope, at)| {
                let refusals = self.drafts.refusals.get(*scope).copied().unwrap_or(1);
                let pauses = RETRY_PAUSES[refusals.clamp(1, RETRY_PAUSES.len()) - 1];
                at.elapsed() >= wait.saturating_mul(pauses)
            })
            .map(|(scope, _)| scope.clone())
            .collect();
        for scope in due {
            if open.as_ref() == Some(&scope) {
                self.save_draft();
            } else if let Some(text) = self.waiting_draft(&scope) {
                // With the text of sends from there still out, which the store is to
                // keep until the send queue holds them.
                self.write_draft_of(scope, text);
            } else if !self
                .offline_drafts
                .waits_for_room(self.user_id.as_deref(), &scope)
            {
                self.drafts.unsaved.remove(&scope);
                self.drafts.refusals.remove(&scope);
            }
        }
    }

    /// The drafts the store has refused and not taken since, as they are now: nobody has them
    /// but the app.
    fn refused_drafts(&self) -> Vec<(Scope, String)> {
        let open = self.draft_scope();
        let waits = self.user_id.as_deref();
        let waits = waits.and_then(|owner| self.offline_drafts.by_owner.get(owner));
        let refused = self.drafts.unsaved.keys();
        let each = refused.filter_map(|scope| {
            let text = if open.as_ref() == Some(scope) {
                Some(self.draft_text(scope))
            } else {
                self.waiting_draft(scope)
                    // Its room is not listed yet.
                    .or_else(|| waits?.pending_restore.get(scope).cloned())
            };
            Some((scope.clone(), text?))
        });
        each.collect()
    }

    /// `text`, the draft of `scope`, was handed to the worker in the send `hand`.
    pub(super) fn hand_draft(&mut self, hand: Hand, scope: Scope, text: String) {
        if text.trim().is_empty() {
            return;
        }
        self.drafts.hands += 1;
        let order = self.drafts.hands;
        self.drafts
            .handed
            .insert(hand, Handed { scope, text, order });
    }

    /// The send queue holds what `hand` sent: its text is no draft any more. The store
    /// keeps what else is out from there, and what is written there now
    /// (`Drafts::to_store`). Stale answers are ignored.
    pub(super) fn draft_queued(&mut self, hand: Hand) {
        let Some(handed) = self.drafts.handed.remove(&hand) else {
            return;
        };
        if self.logged_out {
            return;
        }
        let scope = handed.scope;
        if self.draft_scope().as_ref() == Some(&scope) {
            self.write_draft(true);
        } else if let Some(text) = self.waiting_draft(&scope) {
            let kept = self.drafts.to_store(&scope, text.clone());
            if self.drafts.stored.get(&scope) != Some(&kept) {
                self.write_draft_of(scope, text);
            }
        }
    }

    /// What `hand` took is gone with its room: nothing to give back, nor to keep.
    pub(super) fn forget_hand(&mut self, hand: Hand) {
        self.drafts.handed.remove(&hand);
    }

    /// What `hand` sent never reached the send queue: its text goes back to its
    /// conversation, above anything written there since, and into the store. A toast
    /// says why (`reason`). Stale answers are ignored.
    /// False if `hand` took no text (files without a caption) or was answered already.
    pub(super) fn draft_not_sent(&mut self, hand: Hand, reason: &str) -> bool {
        self.give_draft_back(hand, &format!("{reason}. Nothing was sent"))
    }

    /// Puts the text `hand` took back, saying `said` and where it went. False if `hand`
    /// took no text or was answered already.
    pub(super) fn give_draft_back(&mut self, hand: Hand, said: &str) -> bool {
        let Some(Handed { scope, text, .. }) = self.drafts.handed.remove(&hand) else {
            return false;
        };
        match self.put_text_back(scope, &text) {
            Back::Dropped => {}
            Back::Nowhere => self.show_toast(said),
            Back::Composer => self.show_toast(format!("{said}: the text is back in the composer")),
            Back::Waiting => self.show_toast(format!("{said}: the text waits in its conversation")),
        }
        true
    }

    /// The worker that had the messages and the files' captions out is gone (a crash, a
    /// restart of the session): none of them will be answered, and their texts come
    /// back, each to its conversation, as `give_draft_back` puts them, without a toast
    /// for each (the caller says it once). The newest goes back first, so that the oldest
    /// ends up on top, as they were written. The caption of a big upload stays: the
    /// upload waits to be tried again. True if any text came back.
    pub(super) fn give_sends_back_on_restart(&mut self) -> bool {
        let mut out: Vec<(u64, Hand)> = self
            .drafts
            .handed
            .iter()
            .filter(|(hand, _)| matches!(hand, Hand::Text(_) | Hand::Files(_)))
            .map(|(hand, handed)| (handed.order, *hand))
            .collect();
        out.sort_unstable_by_key(|(order, _)| std::cmp::Reverse(*order));
        // All are taken first: one given back is then stored without the others above it
        // (`Drafts::to_store`), which come back into the text themselves.
        let out: Vec<Handed> = out
            .into_iter()
            .filter_map(|(_, hand)| self.drafts.handed.remove(&hand))
            .collect();
        let mut back = false;
        for Handed { scope, text, .. } in out {
            back |= matches!(
                self.put_text_back(scope, &text),
                Back::Composer | Back::Waiting
            );
        }
        back
    }

    /// Puts `text`, which a send took from `scope`, back there: into the composer if it
    /// is open (`put_back_open`), or into the draft waiting there, and into the store.
    fn put_text_back(&mut self, scope: Scope, text: &str) -> Back {
        if self.logged_out {
            return Back::Dropped;
        }
        // A room that was left meanwhile has no conversation for it to go back to.
        if !self.rooms.iter().any(|room| room.id == scope.0) {
            return Back::Nowhere;
        }
        if self.draft_scope().as_ref() == Some(&scope) {
            self.put_unseen_above(&scope, text, Vec::new(), false);
            self.note_draft();
            self.save_draft();
            Back::Composer
        } else {
            let merged = self.put_unseen_elsewhere(&scope, text, None);
            self.write_draft_of(scope, merged);
            Back::Waiting
        }
    }

    /// A message of ours that was not sent is discarded: its text comes back into the
    /// open conversation's draft, above anything written since, so that one click loses
    /// nothing.
    pub(super) fn put_discarded_back(&mut self, text: &str) {
        let Some(scope) = self.draft_scope() else {
            return;
        };
        self.put_unseen_above(&scope, text, Vec::new(), false);
        self.note_draft();
        self.save_draft();
        self.show_toast("Discarded: the text is back in the composer");
    }

    /// Puts `text` (with its `marks`) back where the open conversation's draft is: the
    /// composer, or behind an edit or a command begun meanwhile. Above what is there: it was
    /// written first.
    fn put_back_open(
        &mut self,
        scope: &Scope,
        text: &str,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            // Where the draft the edit put aside waits, as that draft's own text would
            // go: behind a command kept there it is not put above the command.
            self.merge_into_edit_stash(scope, text);
        } else if self.takes_caption(scope, self.composer.text()) {
            self.attach
                .merge_stashed_draft(scope.clone(), text.to_owned());
        } else if self.waits_for(scope, self.composer.text()) {
            // A command is being written: the text waits aside.
            self.put_aside_above(scope, text, marks);
        } else if self.composer.text().trim().is_empty() && !self.drafts.aside.contains_key(scope) {
            // Also into a reply that was begun but not written yet, as when a reply is
            // begun over a draft.
            self.composer.set_text(text);
            self.clear_completion_marks();
            crate::complete::anchor_marks_in_segment(text, &mut marks, 0);
            self.complete.marks = marks;
            self.sync_completion();
        } else {
            // (A command was deleted: what was aside for it is below as well.)
            self.restore_aside_draft();
            self.merge_draft_with_marks(text, marks);
        }
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
    }

    /// Moves drafts we sent via `SaveDraft` in this session into offline storage when
    /// the worker crashes or enters session error backoff, so a dropped `SaveDraft` is
    /// re-sent once the session reaches `LoggedIn`. Only drafts sent recently enough to
    /// still be in flight enter `dirty` (eligible for `pending-drafts.json` on quit);
    /// older session drafts stay in memory only for reconnect re-sync.
    pub(super) fn stash_sent_drafts_for_restart(&mut self) {
        if self.is_demo() || self.explicit_logout {
            return;
        }
        let owner = self.user_id.as_deref();
        if owner.is_none() {
            return;
        }
        self.offline_drafts
            .written_before_the_file(self.drafts.sent_by_us.keys());
        for (scope, sent_at) in std::mem::take(&mut self.drafts.sent_by_us) {
            if let Some(text) = self.drafts.stored.remove(&scope) {
                let draft = OfflineDraft {
                    text,
                    below_stored: !self.drafts.told.contains(&scope),
                };
                if sent_at.elapsed() <= RECENT_SAVE_DRAFT_WINDOW {
                    self.offline_drafts.record_if_absent(owner, scope, draft);
                } else {
                    self.offline_drafts
                        .record_resend_only_if_absent(owner, scope, draft);
                }
            }
        }
    }

    /// Preserves unsaved open-composer text, recent `SaveDraft`s, drafts the store has
    /// refused, unacknowledged text sends, and a message begun in the "New chat" window in
    /// `offline_drafts` right before `reset_session()` runs for an involuntary session
    /// interruption (`NeedReauth`, `NeedLogin`, `Blocked`). Unless `store_stays`, the store
    /// ends with the session (a login after it is a new device), and every draft the app was
    /// told of is kept, whenever it was stored. Never called on explicit user logout.
    ///
    /// Returns what became of those drafts, also of the ones that were sent or deleted: see
    /// [`Self::tell_last_drafts`].
    pub(super) fn stash_for_session_reset(&mut self, store_stays: bool) -> Vec<LastDraft> {
        if self.is_demo() || self.explicit_logout || self.logged_out {
            return Vec::new();
        }
        let Some(owner) = self.user_id.clone() else {
            return Vec::new();
        };
        self.keep_begun_chat(&owner);
        self.note_draft();
        // The open conversation's draft is kept as written, without what is out. So is what
        // the store has refused elsewhere.
        let mut kept_as_written = HashSet::new();
        for (scope, text) in self.refused_drafts() {
            if self.draft_scope().as_ref() != Some(&scope) {
                kept_as_written.insert(scope.clone());
                self.record_offline(scope, text);
            }
        }
        if let Some(scope) = self.draft_scope() {
            let text = self.draft_text(&scope);
            if self.is_kept_otherwise(&scope, &text, false) {
                kept_as_written.insert(scope.clone());
                self.record_offline(scope, text);
            }
        }
        self.stash_sent_drafts_for_restart();
        if !store_stays {
            // The drafts it had are gone with it, but for those the app was told. (One that was
            // deleted since is kept as that until all the others are.)
            for (scope, text) in std::mem::take(&mut self.drafts.stored) {
                if !text.is_empty() {
                    let draft = OfflineDraft {
                        text,
                        below_stored: !self.drafts.told.contains(&scope),
                    };
                    self.offline_drafts
                        .record_if_absent(Some(&owner), scope, draft);
                }
            }
        }
        // Those that were sent or deleted are not kept without a store to delete them from, but
        // the one that ends may still have them.
        let gone = self.offline_drafts.gone(&owner);
        if !store_stays {
            self.offline_drafts.store_is_gone(&owner);
        }
        // The messages and captions out, which no worker will answer now: their text goes
        // above what is kept of their conversation. What the store was last given holds
        // it already, first and whole (`Drafts::to_store`), and is not given it twice; a
        // draft kept as written never holds it, even where it begins with the same words.
        for (scope, held) in self.drafts.take_sends_out() {
            let existing = self.offline_drafts.kept(Some(&owner), &scope);
            let as_written = kept_as_written.contains(&scope);
            let merged = match existing {
                Some(existing)
                    if !as_written
                        && (*existing == held || existing.starts_with(&format!("{held}\n\n"))) =>
                {
                    continue;
                }
                Some(existing) if !existing.trim().is_empty() => format!("{held}\n\n{existing}"),
                _ => held,
            };
            self.record_offline(scope, merged);
        }
        self.last_drafts(&owner, gone)
    }

    /// Flushes every offline draft belonging to the logged-in account to the live
    /// worker's store, and what the drafts file still waits for. Leaves drafts belonging to a
    /// different account untouched.
    pub(super) fn flush_offline_drafts(&mut self) {
        let Some(user_id) = self.user_id.clone() else {
            return;
        };
        if !self.worker_live() {
            return;
        }
        // One that is in several was changed since: the last word is in `dirty`.
        let mut drafts = match self.offline_drafts.is_file_applied_for(&user_id) {
            true => self.offline_drafts.file_waits.clone(),
            false => HashMap::new(),
        };
        if let Some(bucket) = self.offline_drafts.by_owner.get_mut(&user_id) {
            drafts.extend(bucket.resend_only.drain());
            drafts.extend(bucket.dirty.drain());
        }
        if drafts.is_empty() {
            return;
        }
        if self.rooms.is_empty() {
            let bucket = self.offline_drafts.by_owner.entry(user_id.clone());
            let pending = &mut bucket.or_default().pending_restore;
            for (scope, draft) in &drafts {
                pending
                    .entry(scope.clone())
                    .or_insert_with(|| draft.text.clone());
            }
        }
        for (scope, draft) in drafts {
            if !draft.below_stored {
                // Newer than what the store holds, which the worker may tell yet.
                self.drafts.told.insert(scope.clone());
            }
            self.hand_to_store(scope, draft.text);
        }
        self.offline_drafts.prune_owner(&user_id);
    }

    /// Whether `user_id` is still who is logged in. The drafts file is read for an account, and by
    /// the time it answers the session may be over: nothing of it is for the next one then.
    pub(super) fn is_account(&self, user_id: &str) -> bool {
        self.user_id.as_deref() == Some(user_id)
    }

    /// Merges the drafts of `pending-drafts.json` for `user_id`, each where the draft of its
    /// conversation is ([`Self::merge_file_draft`]), and hands them to the live worker.
    /// Checks liveness and matching user before merging, and refuses to merge a file twice in
    /// one run. True if it was merged. Each stays in the file until the store has said that
    /// it holds it ([`Self::take_pending_drafts_left`]).
    pub fn restore_and_flush_pending_drafts(
        &mut self,
        user_id: &str,
        drafts: Vec<PendingDraft>,
    ) -> bool {
        if self.is_demo() || user_id.is_empty() || self.offline_drafts.is_file_applied_for(user_id)
        {
            return false;
        }
        if !self.worker_live() || !self.is_account(user_id) {
            // Re-queue for when this account's worker becomes live again. What was read is
            // kept: a quit before then writes it back with this run's edits instead of over
            // it.
            if self.is_account(user_id) {
                #[cfg(not(target_family = "wasm"))]
                {
                    self.pending_drafts_load_user = Some(user_id.to_owned());
                }
                self.offline_drafts.unmerged_file = Some((user_id.to_owned(), drafts));
            }
            return false;
        }
        // What this run wrote without a worker goes to that first: the file's go above it.
        self.flush_offline_drafts();
        self.offline_drafts.unmerged_file = None;
        self.offline_drafts.file_waits.clear();
        self.offline_drafts.applied_file_owner = Some(user_id.to_owned());
        let in_file = drafts.len();
        // It speaks of a store that is gone: a run that is killed before the new one has these
        // must not leave it so to the next.
        let outdated = drafts.iter().any(|draft| {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            !draft.below_stored && self.offline_drafts.is_new(&scope)
        });
        for draft in drafts {
            if !draft.room_id.is_empty() {
                let scope = (draft.room_id, draft.thread);
                let draft = OfflineDraft {
                    text: draft.text,
                    below_stored: draft.below_stored,
                };
                self.merge_file_draft(user_id, scope, draft);
            }
        }
        self.offline_drafts.no_file_due();
        let waits = self.offline_drafts.file_waits.len();
        self.offline_drafts.file_changed = waits == 0 || waits < in_file || outdated;
        true
    }

    /// Puts `draft`, which an earlier run left in the drafts file, where the draft of its
    /// conversation is, and into the store. The user has not seen it in this run, so nothing
    /// of it is lost, nor of what they wrote meanwhile: it goes above that, as a stored
    /// draft does that comes late ([`Self::on_stored_draft`]). Only what the store held as
    /// the file was written, and nobody has touched since, gives way to it: it is what the
    /// user made of that. (`draft.below_stored`: they had not seen it, and both stay.)
    fn merge_file_draft(&mut self, owner: &str, scope: Scope, draft: OfflineDraft) {
        let OfflineDraft { text, below_stored } = draft;
        if self.offline_drafts.was_stored_before(owner, &scope, &text) {
            return;
        }
        let open = self.draft_scope().as_ref() == Some(&scope);
        if open {
            self.note_draft();
        }
        let older = self.take_untouched(&scope, open);
        let kept = &self.offline_drafts;
        let text = kept.with_file(owner, &scope, &older, text, below_stored);
        let below_stored = below_stored || kept.stays_below(owner, &scope, &text);
        if !below_stored {
            // The store's was in view as it was written. It may be on its way here.
            self.drafts.told.insert(scope.clone());
        }
        let now = if open {
            if !holds(&self.draft_text(&scope), &text) {
                self.merge_saved_draft(&scope, &text, false);
            }
            let now = self.draft_text(&scope);
            self.drafts.seen = Some((scope.clone(), now.clone()));
            self.drafts.changed = None;
            now
        } else if let Some(waiting) = self.waiting_draft(&scope) {
            match text.trim().is_empty() || holds(&waiting, &text) {
                true => waiting,
                false => self.put_unseen_elsewhere(&scope, &text, Some(0)),
            }
        } else {
            // Its room is not listed yet: it is put there once it is.
            let bucket = self.offline_drafts.by_owner.entry(owner.to_owned());
            let pending = &mut bucket.or_default().pending_restore;
            let written = pending.entry(scope.clone()).or_default();
            if !holds(written, &text) {
                *written = above(&text, written);
            }
            written.clone()
        };
        let kept = OfflineDraft {
            text: now.clone(),
            below_stored,
        };
        self.offline_drafts.file_waits.insert(scope.clone(), kept);
        self.write_draft_of(scope, now);
    }

    /// Takes out of the conversation `scope` the draft the store held, as far as this run has
    /// left it as it came: all that is there, or the part the user has not had a look at,
    /// above what they wrote. Empty if it is not there, or no more as it came. (Behind a
    /// command or an edit it stays: the user gets both back.)
    fn take_untouched(&mut self, scope: &Scope, open: bool) -> String {
        let ours = self.drafts.sent_by_us.contains_key(scope) || (open && self.drafts.touched);
        let kept = &self.offline_drafts;
        let owner = self.user_id.as_deref().unwrap_or_default();
        // (While it refuses what it was given, what it said to hold is older than that.)
        let refused = self.drafts.unsaved.contains_key(scope);
        let stored = match self.drafts.stored.get(scope).filter(|_| !refused) {
            // (Or what they wrote is gone again.)
            Some(stored) if !ours || kept.is_as_told(owner, scope, stored) => stored.clone(),
            Some(_) => String::new(),
            // The store refused it since.
            None => kept.as_told(owner, scope),
        };
        if !open {
            if stored.is_empty() {
                return stored;
            }
            let listed = self.rooms.iter().any(|room| room.id == scope.0);
            let waiting = if listed {
                self.waiting_text(scope)
            } else {
                // It waits for its room to be listed.
                let owner = self.user_id.as_deref().unwrap_or_default();
                let kept = self.offline_drafts.by_owner.get_mut(owner);
                kept.and_then(|kept| kept.pending_restore.get_mut(scope))
            };
            return match waiting {
                Some(waiting) if *waiting == stored => std::mem::take(waiting),
                _ => String::new(),
            };
        }
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return String::new();
        }
        let text = self.composer.text();
        if !stored.is_empty() && text == stored {
            self.drafts.unseen = None;
            self.take_top_of_composer(stored.len());
            return stored;
        }
        let there = self.unseen_draft_in_composer().is_some();
        let Some(unseen) = self.drafts.unseen.as_mut().filter(|_| there) else {
            return String::new();
        };
        // Written on right behind it, it is the user's. (What else is unseen below it stays.)
        let len = std::mem::take(&mut unseen.stored);
        let below = &text[len..];
        // (Nor does a command below it become one that stands alone.)
        if len == 0 || !(below.is_empty() || below.starts_with("\n\n")) || starts_with_slash(below)
        {
            return String::new();
        }
        let older = text[..len].to_owned();
        let rest = unseen.text[len..].strip_prefix("\n\n");
        let rest = rest.unwrap_or_default().to_owned();
        if rest.is_empty() {
            self.drafts.unseen = None;
        } else {
            unseen.text = rest;
        }
        self.take_top_of_composer(len);
        older
    }

    /// Marks the on-disk `pending-drafts.json` as locked (e.g. written by a newer version,
    /// timed out while reading, or unable to be moved aside) so quitting will not
    /// overwrite it.
    pub fn mark_pending_drafts_file_locked(&mut self) {
        self.offline_drafts.mark_file_locked();
    }

    /// `user_id`, who has logged in, has no `pending-drafts.json`. (If another account has
    /// logged in since, its file is still to be read.)
    #[cfg(not(target_family = "wasm"))]
    pub fn no_pending_drafts_file(&mut self, user_id: &str) {
        if self.offline_drafts.file_due.as_deref() == Some(user_id) {
            self.offline_drafts.clear_file_locked();
            self.offline_drafts.no_file_due();
        }
    }

    /// What `pending-drafts.json` is to hold from now on, once for each change: the drafts of
    /// it that the store has not said it holds, as they are now. Without any it can go. (One
    /// that stayed there though it is stored would be put over what became of it, if this run
    /// is killed.) Never while the file there is one that is left alone. It is asked for once
    /// the change before is done.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_left(&mut self) -> Option<PendingDraftsFile> {
        self.offline_drafts.file_is_written = false;
        let changed = std::mem::take(&mut self.offline_drafts.file_changed);
        if !changed || self.offline_drafts.file_locked {
            return None;
        }
        let owner = self.offline_drafts.applied_file_owner.clone()?;
        self.offline_drafts.file_is_written = true;
        let left = self.offline_drafts.file_waits.clone();
        Some(PendingDraftsFile::new(owner, left))
    }

    /// The same as the app closes, once the worker has said its last: what the store has
    /// refused is not tried again, and the file holds it too.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_at_close(&mut self) -> Option<PendingDraftsFile> {
        if let Some(owner) = self.user_id.clone()
            && !self.logged_out
            && !self.offline_drafts.file_is_last
        {
            for (scope, text) in self.refused_drafts() {
                let draft = OfflineDraft {
                    text: self.drafts.to_store(&scope, text),
                    below_stored: !self.drafts.told.contains(&scope),
                };
                self.offline_drafts
                    .keep_in_file(owner.clone(), scope, draft);
            }
        }
        self.take_pending_drafts_left()
    }

    /// Clears a prior lock once `pending-drafts.json` is readable again.
    pub fn clear_pending_drafts_file_locked(&mut self) {
        self.offline_drafts.clear_file_locked();
    }

    #[cfg(test)]
    pub(crate) fn age_sent_draft_for_test(&mut self, room_id: &str, age: Duration) {
        let scope = (room_id.to_owned(), None);
        if let Some(at) = self.drafts.sent_by_us.get_mut(&scope)
            && let Some(earlier) = Instant::now().checked_sub(age)
        {
            *at = earlier;
        }
    }

    /// Applies any restored offline drafts into `self.rooms`, `self.threads.drafts`, and
    /// the open composer once `MatrixEvent::Rooms` arrives for the owning account.
    pub(super) fn apply_pending_restored_drafts(&mut self) {
        let Some(user_id) = self.user_id.clone() else {
            return;
        };
        let pending: Vec<(Scope, String)> = match self.offline_drafts.by_owner.get_mut(&user_id) {
            Some(bucket) if !bucket.pending_restore.is_empty() => {
                bucket.pending_restore.drain().collect()
            }
            _ => return,
        };
        let open_scope = self.attach_scope();
        let mut remaining = HashMap::new();
        for (scope, text) in pending {
            if !self.rooms.iter().any(|room| room.id == scope.0) {
                remaining.insert(scope, text);
                continue;
            }
            if open_scope.as_ref() == Some(&scope) {
                self.merge_saved_draft(&scope, &text, false);
                let now = self.draft_text(&scope);
                self.drafts.seen = Some((scope.clone(), now));
            } else if let Some(thread_key) = scope.1.clone() {
                let key = (scope.0.clone(), thread_key);
                if text.is_empty() {
                    self.threads.drafts.remove(&key);
                } else {
                    self.threads.drafts.insert(key, text);
                }
            } else if let Some(room) = self.rooms.iter_mut().find(|r| r.id == scope.0) {
                room.draft = text;
            }
            // The store has refused it: it did not know the room yet.
            if !self.drafts.stored.contains_key(&scope) {
                let now = match open_scope.as_ref() == Some(&scope) {
                    true => self.draft_text(&scope),
                    false => self.waiting_draft(&scope).unwrap_or_default(),
                };
                self.write_draft_of(scope, now);
            }
        }
        if !remaining.is_empty() {
            // (Nothing else may be kept for the account by now.)
            let bucket = self.offline_drafts.by_owner.entry(user_id.clone());
            bucket.or_default().pending_restore.extend(remaining);
        }
        self.offline_drafts.prune_owner(&user_id);
    }

    /// Collects every unsent offline draft that has not yet been handed to a live
    /// `LoggedIn` worker (including drafts held across a login/reauth reset or edited
    /// while the worker was down). Returns `None` in demo mode, after an explicit logout,
    /// when the on-disk file is locked (newer version or unreadable), or when nothing
    /// needs persisting.
    pub fn take_unsaved_drafts_for_quit(&mut self) -> Option<PendingDraftsFile> {
        if self.is_demo() || self.explicit_logout {
            return None;
        }
        self.snapshot_open_draft_for_quit();
        if self.offline_drafts.file_locked {
            let count = self.offline_drafts.total_dirty();
            if count > 0 {
                tracing::warn!(
                    count,
                    "skipping pending offline drafts write because an existing drafts file is locked or unreadable"
                );
            }
            return None;
        }
        let quit_owner = self.offline_drafts.quit_owner(self.user_id.as_deref());
        // A file that was read and not merged is written anew also where this run has nothing
        // to write, or it goes: the next start would take it for newer than what this run has
        // stored.
        let read = self.offline_drafts.unmerged_file.take();
        let owner = quit_owner.or_else(|| read.as_ref().map(|(owner, _)| owner.clone()))?;
        let read = read.filter(|(file_owner, _)| *file_owner == owner);
        let was_read = read.is_some();
        // (What waits for its room to be listed stays: the store may refuse it as the app
        // closes.)
        let bucket = self.offline_drafts.by_owner.get_mut(&owner);
        let (mut dirty, resend_only) = bucket.map_or_else(Default::default, |bucket| {
            (
                std::mem::take(&mut bucket.dirty),
                std::mem::take(&mut bucket.resend_only),
            )
        });
        self.offline_drafts.clear_owner_if_empty();
        // What was in the file and is not in the store yet, as it is now.
        if self.offline_drafts.is_file_applied_for(&owner) {
            for (scope, draft) in std::mem::take(&mut self.offline_drafts.file_waits) {
                dirty.entry(scope).or_insert(draft);
            }
        }
        // The file as read but not merged: what it holds goes above what this run wrote, as
        // where it is merged.
        if let Some((_, file_drafts)) = read {
            for draft in file_drafts {
                let PendingDraft {
                    room_id,
                    thread,
                    text,
                    below_stored,
                } = draft;
                let scope = (room_id, thread);
                if scope.0.is_empty()
                    || self.offline_drafts.was_stored_before(&owner, &scope, &text)
                {
                    continue;
                }
                // Nobody has touched it (see `take_untouched`), be it that this run has put it
                // into a new store as it was.
                let kept = &self.offline_drafts;
                let untouched = |text: &String| kept.is_as_told(&owner, &scope, text);
                // This run's own draft there is in the store by now, and is not written in
                // plain text: it stays, and the file's goes below it.
                let resent = resend_only.get(&scope).map(|draft| &draft.text);
                let sent = self.drafts.stored.get(&scope);
                let ours = resent.is_some_and(|text| !untouched(text))
                    || (self.drafts.sent_by_us.contains_key(&scope)
                        && !sent.is_some_and(untouched));
                match dirty.entry(scope.clone()) {
                    Entry::Occupied(mut written) => {
                        let written = written.get_mut();
                        if untouched(&written.text) {
                            written.text =
                                kept.with_file(&owner, &scope, &written.text, text, below_stored);
                        } else if !holds(&written.text, &text) {
                            written.text = above(&text, &written.text);
                        }
                        written.below_stored &=
                            below_stored || kept.stays_below(&owner, &scope, &written.text);
                    }
                    Entry::Vacant(_) if ours && text.trim().is_empty() => {}
                    Entry::Vacant(free) => {
                        // (What nobody has touched is in the store, and goes with it.)
                        let told = kept.as_told(&owner, &scope);
                        let whole = kept.with_file(&owner, &scope, &told, text.clone(), false);
                        // (All of what came back stays, so the file's goes below it. Were both
                        // written, the next start would put them below it: until the user was
                        // told, it says once more that this came back.)
                        let all_stays = kept.is_new(&scope) && whole == above(&told, &text);
                        let below_stored = below_stored
                            || ours
                            || all_stays
                            || kept.stays_below(&owner, &scope, &whole);
                        let text = if below_stored { text } else { whole };
                        free.insert(OfflineDraft { text, below_stored });
                    }
                }
            }
        }
        if dirty.is_empty() && !was_read {
            return None;
        }
        // The file is what is written now, whatever it was to become, and whosever it was: it
        // changes once more only for what the store says as the app closes. With nothing to
        // write it goes then ([`Self::take_pending_drafts_at_close`]).
        self.offline_drafts.applied_file_owner = Some(owner.clone());
        self.offline_drafts.file_waits = dirty.clone();
        self.offline_drafts.file_changed = dirty.is_empty();
        self.offline_drafts.file_is_last =
            !self.worker_live() || self.user_id.as_ref() != Some(&owner);
        (!dirty.is_empty()).then(|| PendingDraftsFile::new(owner, dirty))
    }

    /// The account whose `pending-drafts.json` a quit would write over unread, or leave with
    /// drafts that the next start would take for newer than those this run has stored: its
    /// file was neither merged in this run nor read and kept (`unmerged_file`). The terminal
    /// shell reads the file first and hands it over
    /// ([`Self::keep_unmerged_pending_drafts`]), so that a quit never loses what an earlier
    /// run left there, nor what this one wrote.
    #[cfg(not(target_family = "wasm"))]
    pub fn pending_drafts_to_read_before_quit(&mut self) -> Option<String> {
        if self.is_demo() || self.explicit_logout || self.offline_drafts.file_locked {
            return None;
        }
        // Read while there was no worker, which is back: it goes to the store.
        if self.worker_live()
            && let Some((owner, drafts)) = self.offline_drafts.unmerged_file.take()
            && !self.restore_and_flush_pending_drafts(&owner, drafts.clone())
        {
            self.offline_drafts.unmerged_file = Some((owner, drafts));
        }
        self.snapshot_open_draft_for_quit();
        let quit_owner = self.offline_drafts.quit_owner(self.user_id.as_deref());
        let owner = quit_owner.or_else(|| self.offline_drafts.file_due.clone())?;
        let held = self
            .offline_drafts
            .unmerged_file
            .as_ref()
            .is_some_and(|(file_owner, _)| *file_owner == owner);
        (!held && !self.offline_drafts.is_file_applied_for(&owner)).then_some(owner)
    }

    /// Takes `pending-drafts.json` as read at quit for `owner`
    /// ([`Self::pending_drafts_to_read_before_quit`]): merged as at any other time if there is
    /// a worker to store it, else kept for the quit write.
    #[cfg(not(target_family = "wasm"))]
    pub fn keep_unmerged_pending_drafts(&mut self, owner: &str, drafts: Vec<PendingDraft>) {
        if self.worker_live() && self.is_account(owner) {
            self.restore_and_flush_pending_drafts(owner, drafts);
        } else if !owner.is_empty() {
            self.offline_drafts.unmerged_file = Some((owner.to_owned(), drafts));
        }
    }

    /// The open conversation's draft as it is now goes to the store, or while there is no
    /// worker into the offline drafts, which a quit writes. So do the drafts the store has
    /// refused: nobody else has them.
    fn snapshot_open_draft_for_quit(&mut self) {
        self.save_draft();
        // Also capture any non-empty open draft that hasn't been touched since before the
        // crash if it was never confirmed stored.
        if !self.worker_live()
            && let Some(scope) = self.draft_scope()
        {
            let text = self.draft_text(&scope);
            let owner = self.user_id.as_deref();
            if !text.is_empty()
                && !self.offline_drafts.dirty_contains(owner, &scope)
                && self.drafts.stored.get(&scope).map(String::as_str) != Some(text.as_str())
            {
                self.record_offline(scope, text);
            }
        }
        for (scope, text) in self.refused_drafts() {
            let text = self.drafts.to_store(&scope, text);
            self.record_offline(scope, text);
        }
    }

    /// Every tick: saves the draft once nothing was typed for `wait`.
    pub(super) fn save_idle_draft(&mut self, wait: Duration) {
        self.note_draft();
        if self.drafts.changed.is_some_and(|at| at.elapsed() >= wait) {
            self.save_draft();
        }
        self.retry_unsaved_drafts(wait);
    }

    /// The last words to the worker when the app quits: the open draft, then the
    /// order to stop. The worker takes them in this order. Also drops the UI's copy of
    /// the command sender so the channel can close without dropping `App` (and its
    /// temporary voice/picture files) before the worker finishes reading them.
    pub fn shut_down_worker(&mut self) {
        if self.worker_live() {
            self.save_draft();
        }
        self.send_matrix(MatrixCmd::Shutdown);
        self.matrix = None;
    }

    /// Stops the worker immediately after losing session ownership (takeover after
    /// freeze or fatal JS trap, `H1` / `M1`): arms the write fence and sends
    /// [`MatrixCmd::Abandon`] WITHOUT saving drafts, uploads, or tokens.
    pub fn abandon_worker(&mut self) {
        if let Some(matrix) = self.matrix.take() {
            matrix.abandon();
        }
    }

    /// The store has got drafts for `places` that nobody knows of, before the session that begins
    /// with it says anything ([`MatrixEvent::DraftsCameBack`]). What it told before is not all it
    /// has there any more: it tells again, and until then whatever is written goes below it.
    /// (None: nobody knows where, so it is as with a new store.) By a `note` that the app has
    /// heard, a worker that began anew only says the same once more. The store has got nothing
    /// since: were it told anew, a draft that the user has just sent or deleted would be back.
    ///
    /// [`MatrixEvent::DraftsCameBack`]: crate::matrix::MatrixEvent::DraftsCameBack
    pub(super) fn on_drafts_came_back(&mut self, places: Option<Vec<Scope>>, note: Option<u64>) {
        let Some(places) = places else {
            self.drafts.told.clear();
            self.offline_drafts.a_new_store_comes();
            return;
        };
        if std::mem::replace(&mut self.offline_drafts.note_heard, note) == note && note.is_some() {
            return;
        }
        for scope in &places {
            self.drafts.told.remove(scope);
        }
        self.offline_drafts.drafts_came_back(places);
    }

    /// The worker tells the stored draft of `scope`. While the user types there in the shell's
    /// own field it waits for a pause ([`TYPING_PAUSE`]). For the app it is on its way until
    /// then: what is stored meanwhile goes below it, as whenever it comes late.
    pub(super) fn draft_told(&mut self, scope: Scope, text: String) {
        if self.types_in(&scope) {
            self.drafts.late.push((scope, text));
        } else {
            self.on_stored_draft(scope.0, scope.1, text);
        }
    }

    /// Whether the user is typing in `scope` just now, in the shell's own field. (Into an
    /// empty composer anything may come.)
    fn types_in(&self, scope: &Scope) -> bool {
        let edited = self.drafts.edited;
        edited.is_some_and(|at| at.elapsed() < TYPING_PAUSE)
            && self.draft_scope().as_ref() == Some(scope)
            && !self.composer.text().is_empty()
    }

    /// Every tick: the stored drafts that waited for a pause in the typing, once that is there.
    pub(super) fn hear_late_drafts(&mut self) {
        for (scope, text) in std::mem::take(&mut self.drafts.late) {
            // (Waits on, if the user still types.)
            self.draft_told(scope, text);
        }
    }

    /// The session or its worker ends: the stored drafts that waited come first, typing or
    /// not. Afterwards nobody could tell what was written below them.
    pub(super) fn hear_all_late_drafts(&mut self) {
        self.drafts.edited = None;
        self.hear_late_drafts();
    }

    /// The worker reports the draft the store holds for a room or thread that was
    /// opened for the first time. The user has not seen it yet, so whatever they did there
    /// meanwhile it is not lost: it goes above what is written there now, into the empty
    /// composer after a message was sent or a text deleted, or behind an edit or a command
    /// that is under way ([`Self::merge_saved_draft`]). In a conversation that was left it
    /// waits, above what waits there.
    pub(super) fn on_stored_draft(
        &mut self,
        room_id: String,
        thread: Option<String>,
        text: String,
    ) {
        self.note_draft();
        // The room is gone; should it come back, its draft is told again.
        if !self.rooms.iter().any(|room| room.id == room_id) {
            return;
        }
        let scope = (room_id, thread);
        if !self.drafts.told.insert(scope.clone()) {
            return;
        }
        // (A tick, which may bring it, draws nothing by itself.)
        self.dirty = true;
        if self.offline_drafts.file_due.is_some() && !self.offline_drafts.is_new(&scope) {
            self.offline_drafts
                .first_told
                .entry(scope.clone())
                .or_insert_with(|| text.clone());
        }
        // What was written since the conversation was opened went below it into the store.
        // Where the worker was restarted since, that is what it read.
        let written = self.drafts.stored.remove(&scope).unwrap_or_default();
        let unseen: &str = match text.strip_suffix(written.as_str()) {
            Some("") => "",
            Some(above) if !written.is_empty() => above.strip_suffix("\n\n").unwrap_or(&text),
            _ => &text,
        };
        let open = self.draft_scope().as_ref() == Some(&scope);
        let here = match open {
            true => self.draft_text(&scope),
            false => self.waiting_draft(&scope).unwrap_or_default(),
        };
        let owner = self.user_id.as_deref();
        self.offline_drafts
            .told_by_new_store(owner, &scope, unseen, &here);
        self.drafts
            .stored
            .insert(scope.clone(), below_stored(&text, &written));
        if open {
            self.merge_saved_draft(&scope, unseen, false);
            if let Some(came) = &mut self.drafts.unseen
                && came.scope == scope
                && came.text.starts_with(unseen)
            {
                came.stored = unseen.len();
            }
        } else if !unseen.trim().is_empty()
            && self
                .waiting_draft(&scope)
                .is_none_or(|waiting| waiting.trim() != unseen.trim())
        {
            self.put_unseen_elsewhere(&scope, unseen, Some(unseen.len()));
        }
        let now = match open {
            true => self.draft_text(&scope),
            false => self.waiting_draft(&scope).unwrap_or_default(),
        };
        let kept = self.drafts.to_store(&scope, now.clone());
        let differs = self.is_kept_otherwise(&scope, &kept, false);
        if open {
            self.drafts.seen = Some((scope, now));
            // Stored at the next pause.
            if differs {
                self.drafts.touched = true;
                self.drafts.changed = Some(Instant::now());
            }
        } else if differs {
            self.write_draft_of(scope, now);
        }
    }

    /// A room is gone from the list (left, declined, or removed from it): nothing
    /// kept for its drafts stays, here or in the store. Should the room come back,
    /// it starts empty.
    pub(super) fn forget_room_drafts(&mut self, room_id: &str) {
        let mut threads = self.forget_thread_drafts(room_id);
        // Threads whose drafts are only in the store, as far as known.
        threads.extend(
            self.drafts
                .stored
                .keys()
                .filter(|(room, _)| room == room_id)
                .filter_map(|(_, thread)| thread.clone()),
        );
        threads.sort();
        threads.dedup();
        self.drafts.stored.retain(|(room, _), _| room != room_id);
        self.drafts
            .sent_by_us
            .retain(|(room, _), _| room != room_id);
        self.drafts.aside.retain(|(room, _), _| room != room_id);
        self.drafts.late.retain(|((room, _), _)| room != room_id);
        self.drafts
            .unseen_elsewhere
            .retain(|(room, _), _| room != room_id);
        // Nothing is written there any more: not again after a refusal, nor once a
        // send from there is queued (`waiting_draft` knows the room no more).
        self.drafts.unsaved.retain(|(room, _), _| room != room_id);
        self.drafts.refusals.retain(|(room, _), _| room != room_id);
        if let Some(user_id) = self.user_id.clone() {
            if self.offline_drafts.is_file_applied_for(&user_id) {
                let waits = &self.offline_drafts.file_waits;
                let gone = waits.keys().filter(|(room, _)| room == room_id);
                for scope in gone.cloned().collect::<Vec<_>>() {
                    self.offline_drafts.no_wait_for(&scope);
                }
            }
            if let Some(bucket) = self.offline_drafts.by_owner.get_mut(&user_id) {
                bucket.dirty.retain(|(room, _), _| room != room_id);
                bucket.resend_only.retain(|(room, _), _| room != room_id);
                bucket
                    .pending_restore
                    .retain(|(room, _), _| room != room_id);
            }
            self.offline_drafts.prune_owner(&user_id);
        }
        self.drafts.told.retain(|(room, _)| room != room_id);
        if matches!(&self.drafts.unseen, Some(unseen) if unseen.scope.0 == room_id) {
            self.drafts.unseen = None;
        }
        if matches!(&self.drafts.seen, Some(((room, _), _)) if room == room_id) {
            self.drafts.seen = None;
        }
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_some_and(|pending| pending.room_id == room_id)
        {
            self.fs_queries.pending_send = None;
        }
        self.forget_big_uploads(room_id);
        self.attach.forget_room_with(room_id, &self.big_uploads);
        self.forget_room_marks(room_id);
        self.send_matrix(MatrixCmd::ForgetDrafts {
            room_id: room_id.to_owned(),
            threads,
        });
    }
}

/// Atomically writes `file` to `path` with owner-only (`0600`) permissions via
/// [`crate::storage::write_whole`]. Never logs file paths, account IDs, or draft contents.
/// What is more than a start reads back goes into a file beside it ([`limits`]), and so does the
/// file of another account that is there ([`accounts`]).
#[cfg(not(target_family = "wasm"))]
pub fn write_pending_drafts(path: &Path, file: &PendingDraftsFile) {
    if file.drafts.is_empty() || file.owner.is_empty() {
        return;
    }
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not create directory for pending offline drafts"
        );
        return;
    }
    accounts::put_others_aside(path, &file.owner);
    let Ok(bytes) = limits::to_write(path, file) else {
        tracing::warn!("could not serialize pending offline drafts");
        return;
    };
    if let Err(err) = crate::storage::write_whole(path, &bytes, crate::storage::Readers::Owner) {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not write pending offline drafts"
        );
    }
}

/// Empties `pending-drafts.json` where it is, for `owner`: the file stays, holding no
/// draft, so a next run applies nothing again. For a file that was applied but could be
/// neither removed nor set aside (a folder that takes no new names); never follows a
/// link, and writes nothing but a regular file.
#[cfg(not(target_family = "wasm"))]
pub fn empty_pending_drafts_in_place(path: &Path, owner: &str) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = serde_json::to_vec(&PendingDraftsFile {
        version: PENDING_DRAFTS_VERSION,
        owner: owner.to_owned(),
        drafts: Vec::new(),
    })
    .map_err(std::io::Error::other)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let mut file = opts.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    file.set_len(0)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

/// Inspects and parses `pending-drafts.json` for `user_id` without following symlinks,
/// reading at most [`limits::MAX_BYTES`] and one, and without deleting the file.
/// Damaged or oversized files are set aside as `pending-drafts.json.damaged` (never
/// deleted unread); newer versions and other accounts' files are left untouched. If the file of
/// `user_id` lies beside it, that takes its place first ([`accounts`]).
#[cfg(not(target_family = "wasm"))]
pub fn load_pending_drafts_for_user(path: &Path, user_id: &str) -> PendingDraftsLoad {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let set_aside = || match crate::storage::set_aside_path(path, PENDING_DRAFTS_DAMAGED_LABEL) {
        Ok(()) => {
            tracing::warn!("pending offline drafts file could not be read: set aside");
            PendingDraftsLoad::DamagedSetAside
        }
        Err(err) => {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not set aside damaged pending offline drafts file"
            );
            PendingDraftsLoad::Locked
        }
    };

    accounts::bring_back(path, user_id);
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return PendingDraftsLoad::Missing;
        }
        Err(_) => return set_aside(),
    };
    if !meta.file_type().is_file() {
        // Never follow symlinks or open FIFOs/directories.
        return PendingDraftsLoad::Locked;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let opened = match opts.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return PendingDraftsLoad::Missing;
        }
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return PendingDraftsLoad::Locked;
        }
        Err(_) => return set_aside(),
    };
    if !opened.metadata().is_ok_and(|m| m.file_type().is_file()) {
        return PendingDraftsLoad::Locked;
    }
    let mut bytes = Vec::new();
    let read_res = opened
        .take(limits::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes);
    if read_res.is_err() || bytes.len() > limits::MAX_BYTES {
        return set_aside();
    }
    match serde_json::from_slice::<PendingDraftsVersion>(&bytes) {
        Ok(found) if found.version > PENDING_DRAFTS_VERSION => {
            return PendingDraftsLoad::Locked;
        }
        Ok(found) if found.version == PENDING_DRAFTS_VERSION => {}
        Ok(_) | Err(_) => return set_aside(),
    }
    let Ok(mut file) = serde_json::from_slice::<PendingDraftsFile>(&bytes) else {
        return set_aside();
    };
    if file.owner.is_empty() {
        return set_aside();
    }
    if file.owner != user_id {
        return PendingDraftsLoad::OtherOwner;
    }
    file.drafts.retain(|d| !d.room_id.is_empty());
    // (1.9.4 and older ones wrote as many as there were.)
    if file.drafts.len() > limits::MAX_DRAFTS {
        let Ok(fits) = limits::leave_out(path, &file) else {
            return set_aside();
        };
        write_pending_drafts(path, &fits);
        file = fits;
    }
    PendingDraftsLoad::Ready(file.drafts)
}

#[cfg(not(target_family = "wasm"))]
mod accounts;
mod known;
mod last;
#[cfg(not(target_family = "wasm"))]
mod limits;

#[cfg(not(target_family = "wasm"))]
pub use accounts::bring_back as bring_back_pending_drafts;
#[cfg(not(target_family = "wasm"))]
pub use limits::keep_left_out_drafts;

#[cfg(test)]
pub(super) mod late;
#[cfg(test)]
mod orders;

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Drafts {
    stored,
    seen,
    touched,
    changed,
    told,
    edited,
    late,
    unseen,
    unseen_elsewhere,
    aside,
    handed,
    sends,
    hands,
    unsaved,
    refusals,
    told_unsaved,
    discarded,
    sent_by_us,
});

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(OfflineDrafts {
    active_owner,
    by_owner,
    applied_file_owner,
    file_waits,
    file_changed,
    file_is_written,
    file_due,
    first_told,
    file_is_last,
    store_is_new,
    came_back,
    note_heard,
    new_stores,
    given,
    file_locked,
    unmerged_file,
    kept_chats,
});

#[cfg(test)]
mod tests;
