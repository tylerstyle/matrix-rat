//! The drafts that the app keeps itself, for as long as no worker takes them: while the session is
//! interrupted, after a crash of the worker, and those of an account that is not logged in just now.
//! Once its session is back they go to the store and into their conversations. Also what the store
//! of a new session had of its own, which they must not write over ([`NewStore`]).
//!
//! If the app is closed before that, they go into a file: `file.rs`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::above;
use super::file::PendingDraft;
use crate::app::App;
use crate::app::attach::Scope;
use crate::matrix::{LastDraft, holds};
use crate::time::Instant;

/// A draft to be handed to the worker once there is one.
#[derive(Clone)]
pub(super) struct OfflineDraft {
    pub(super) text: String,
    /// See [`PendingDraft::below_stored`].
    pub(super) below_stored: bool,
}

/// A draft that was handed to the worker, which has not said yet what became of it.
struct Unanswered {
    save: u64,
    since: Instant,
}

/// Per-account offline drafts held inside [`OfflineDrafts`].
#[derive(Default)]
pub(super) struct OwnerOfflineDrafts {
    /// Drafts edited while offline, carried across a crash/restart from recent saves, or
    /// loaded from `pending-drafts.json` and not yet handed to a live `LoggedIn` worker.
    /// Persisted to `pending-drafts.json` if the user quits before reconnecting.
    pub(super) dirty: HashMap<Scope, OfflineDraft>,
    /// Older `SaveDraft` entries kept in memory only for reconnect re-sync; never written
    /// to plaintext `pending-drafts.json` on quit because they were already sent well
    /// before the outage.
    pub(super) resend_only: HashMap<Scope, OfflineDraft>,
    /// Drafts waiting to be applied into `rooms`, `threads.drafts`, or the open composer
    /// once `MatrixEvent::Rooms` arrives.
    pub(super) pending_restore: HashMap<Scope, String>,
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
    /// What else the user was shown for a conversation, be it by the first store: a draft that they
    /// had sent or deleted as the store ended that knew, and one whose last part they had written
    /// before it was told. A text of the drafts file that is in one of these does not come back.
    shown: HashMap<Scope, Vec<String>>,
}

/// Where a new store has drafts that this run did not put there, as far as it has said so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ItsOwn {
    /// Only where it said that some came back ([`OfflineDrafts::drafts_came_back`]).
    #[default]
    Named,
    /// So it is once the session begins, which says that first.
    NotSaidYet,
    /// It could not say where.
    Anywhere,
}

/// Offline drafts held on `App` outside `Drafts` so session resets (`NeedReauth`,
/// `NeedLogin`, `Blocked`) never discard unsent drafts. Only an explicit user logout
/// clears them; only a `LoggedIn` for the matching account flushes them into the store.
///
/// The terminal shell writes them into `pending-drafts.json` on quit. A page of the browser
/// leaves what its store has not confirmed in the browser's storage (`reload.rs`); what is said
/// of "the file" here is said of that as well.
#[derive(Default)]
pub struct OfflineDrafts {
    /// Most recent account that recorded or restored offline drafts (`@user:server`),
    /// chosen first if quitting while disconnected.
    active_owner: Option<String>,
    /// Drafts keyed by account ID so switching accounts (e.g. `NeedLogin` -> account B)
    /// neither leaks account A's drafts to account B nor drops account B's offline drafts.
    pub(super) by_owner: HashMap<String, OwnerOfflineDrafts>,
    /// Account whose `pending-drafts.json` file was already merged and flushed in this
    /// run, so a repeated `LoggedIn` or a failed file removal can never apply it twice.
    pub(super) applied_file_owner: Option<String>,
    /// The conversations of that file whose draft the store has not said it holds
    /// ([`MatrixEvent::DraftSaved`]), with the draft as it is now. Until then the file is
    /// what keeps it, and stays; a quit before then writes these again.
    ///
    /// In the browser these are all drafts that the store has not said it holds.
    ///
    /// [`MatrixEvent::DraftSaved`]: crate::matrix::MatrixEvent::DraftSaved
    pub(super) file_waits: HashMap<Scope, OfflineDraft>,
    /// The drafts handed to a worker so far; kept by `clear`, so that an answer from before a
    /// logout is never taken for that to a later one.
    saves: u64,
    /// The last one of each conversation, until it is answered. What the store says of an earlier
    /// one tells nothing of the draft as it is now.
    last_saves: HashMap<Scope, Unanswered>,
    /// The store has taken drafts of that file: it is to hold `file_waits` only, or to go.
    pub(super) file_changed: bool,
    /// The shell has got what the file is to hold and has not asked again, so it may still be
    /// writing it.
    pub(super) file_is_written: bool,
    /// The account for which the file was read, until the app hears that it is logged in
    /// (`at_login.rs`).
    pub(in crate::app) file_read_for: Option<String>,
    /// The account whose file may still be read in this run: the one that logged in last, if it
    /// could not be read before that.
    pub(super) file_due: Option<String>,
    /// By account, until its file is read: what the store this run began with held for the
    /// conversations the user was shown its draft of. (Also while another account is here: the
    /// file is read once the first one is back.) A text of the file that is in there was stored by
    /// an earlier run, which ended before it could remove the file. Empty where only this run is
    /// known to have written. What a new store tells is not in it ([`Self::new_stores`]): the file
    /// knows nothing of that, and takes the place of none of it.
    first_told: HashMap<String, HashMap<Scope, String>>,
    /// The app was quit without a session, and the file is written: what an earlier one
    /// still says of its store changes nothing in it.
    pub(super) file_is_last: bool,
    /// A session has ended for good in this run, so the store of the next one is a new one:
    /// see [`Self::a_new_store_comes`].
    store_is_new: bool,
    /// Where that has drafts which this run did not put there.
    its_own: ItsOwn,
    /// Where the store there was has got drafts since: see [`Self::drafts_came_back`].
    came_back: HashSet<Scope>,
    /// The number of the note by which that was said last ([`App::on_drafts_came_back`]).
    pub(super) note_heard: Option<u64>,
    /// What the new stores of each account had of their own.
    new_stores: HashMap<String, NewStore>,
    /// The account whose session has ended, and the drafts that its store was given last
    /// ([`App::tell_last_drafts`]). Those it says it has are let go of ([`Self::let_go`]).
    pub(super) given: Option<(String, HashMap<Scope, String>)>,
    /// True when the on-disk file belongs to a newer version, could not be read within
    /// the timeout, or could not be set aside; quitting will not overwrite it.
    pub(super) file_locked: bool,
    /// The account's `pending-drafts.json` as read but not merged yet: that is done as the app
    /// hears of its login. A quit before that writes it back with this run's edits instead of
    /// over it.
    pub(super) unmerged_file: Option<(String, Vec<PendingDraft>)>,
    /// By account, the message that was begun in the "New chat" window as the session ended.
    /// Its chat is not there, so it is no draft: the window opens again with it
    /// ([`App::reopen_begun_chat`]).
    pub(in crate::app) kept_chats: HashMap<String, crate::app::begun::KeptChat>,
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
        let first_told: usize = self.first_told.values().map(HashMap::len).sum();
        f.debug_struct("OfflineDrafts")
            .field("has_owner", &self.active_owner.is_some())
            .field("owners", &self.by_owner.len())
            .field("dirty", &dirty)
            .field("resend_only", &resend_only)
            .field("pending_restore", &pending_restore)
            .field("file_applied", &self.applied_file_owner.is_some())
            .field("file_waits", &self.file_waits.len())
            .field("saves", &self.saves)
            .field("last_saves", &self.last_saves.len())
            .field("file_changed", &self.file_changed)
            .field("file_is_written", &self.file_is_written)
            .field("file_read_for", &self.file_read_for.is_some())
            .field("file_due", &self.file_due.is_some())
            .field("first_told", &first_told)
            .field("file_is_last", &self.file_is_last)
            .field("store_is_new", &self.store_is_new)
            .field("its_own", &self.its_own)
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
    pub(in crate::app) fn clear(&mut self) {
        self.active_owner = None;
        self.by_owner.clear();
        self.applied_file_owner = None;
        self.file_waits.clear();
        self.last_saves.clear();
        self.file_changed = false;
        self.file_is_written = false;
        self.file_is_last = false;
        self.store_is_new = false;
        self.its_own = ItsOwn::Named;
        self.came_back.clear();
        self.note_heard = None;
        self.new_stores.clear();
        self.given = None;
        self.file_read_for = None;
        self.file_due = None;
        self.first_told.clear();
        self.file_locked = false;
        self.unmerged_file = None;
        self.kept_chats.clear();
    }

    /// The file of `user_id`, who logs in, was not read.
    pub(in crate::app) fn file_due_for(&mut self, user_id: &str) {
        self.file_due = Some(user_id.to_owned());
    }

    /// `owner`, who is logged in, if their file is still to be read. Another account's may be due as
    /// well, which was here before, and whatever the store tells now is not of that one.
    fn whose_file_is_due<'a>(&self, owner: Option<&'a str>) -> Option<&'a str> {
        owner.filter(|owner| self.file_due.as_deref() == Some(*owner))
    }

    /// The store told `owner` `text` for `scope`. What it tells later, or a new one, is not from
    /// before.
    pub(super) fn told_first(&mut self, owner: Option<&str>, scope: &Scope, text: &str) {
        let owner = self.whose_file_is_due(owner);
        if let Some(owner) = owner.filter(|_| !self.is_new(scope)) {
            let first = self.first_told.entry(owner.to_owned()).or_default();
            first
                .entry(scope.clone())
                .or_insert_with(|| text.to_owned());
        }
    }

    /// What the store this run began with told `owner` for `scope`, as far as that is known.
    fn first(&self, owner: &str, scope: &Scope) -> Option<&String> {
        self.first_told.get(owner)?.get(scope)
    }

    /// The session of `owner` ends, and this run has written the drafts of `scopes`: what the next
    /// one tells of them is no draft from before, unless this one was told that already.
    fn written_before_the_file<'a>(
        &mut self,
        owner: Option<&str>,
        scopes: impl Iterator<Item = &'a Scope>,
    ) {
        for scope in scopes {
            self.told_first(owner, scope, "");
        }
    }

    /// No file of `owner`, the account that logged in last, will be read any more: it was, or
    /// there is none.
    pub(super) fn no_file_due(&mut self, owner: &str) {
        self.file_due = None;
        self.first_told.remove(owner);
    }

    /// Whether nothing on the disk takes the place of what came back into the store: no file is
    /// left that this run has not read, and what it changes in one is written. (One that cannot
    /// be read may be at the next start.)
    pub(in crate::app) fn file_is_settled(&self) -> bool {
        self.file_due.is_none() && !self.file_changed && !self.file_is_written
    }

    /// Whether `text` of the file was in the store as it told its draft: the user was shown it,
    /// and whatever they did with it since stays so.
    pub(super) fn was_stored_before(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let first = self.first(owner, scope).map_or("", String::as_str);
        let held = self.held_by_new_stores(owner, scope);
        let store = self.new_stores.get(owner);
        let shown = store.and_then(|store| store.shown.get(scope));
        let shown = shown.into_iter().flatten().map(String::as_str);
        let mut told = [first, held].into_iter().chain(shown);
        !text.trim().is_empty() && told.any(|told| holds(told, text))
    }

    /// `draft` of `scope` goes to the store, or is kept until there is a worker: if the file
    /// waits for its being stored, it waits for this one now. `every`: it waits for each one.
    pub(super) fn note_in_file(
        &mut self,
        owner: Option<&str>,
        scope: &Scope,
        draft: &OfflineDraft,
        every: bool,
    ) {
        if owner.is_some()
            && owner == self.applied_file_owner.as_deref()
            && (every || self.file_waits.contains_key(scope))
        {
            self.file_waits.insert(scope.clone(), draft.clone());
        }
    }

    /// The number of a draft of `scope` that is handed to the worker now.
    pub(super) fn next_save(&mut self, scope: &Scope) -> u64 {
        self.saves += 1;
        let handed = Unanswered {
            save: self.saves,
            since: Instant::now(),
        };
        self.last_saves.insert(scope.clone(), handed);
        self.saves
    }

    /// Whether the answer to `save` speaks of the draft of `scope` as it is now: no later one
    /// was handed over, or kept here, since.
    pub(super) fn was_last_save(&mut self, scope: &Scope, save: u64) -> bool {
        let last = self.last_saves.get(scope);
        let is_last = last.is_some_and(|last| last.save == save);
        if is_last {
            self.last_saves.remove(scope);
        }
        is_last
    }

    /// Whether a draft was handed over of which the store has said nothing yet.
    pub(super) fn waits_for_an_answer(&self) -> bool {
        !self.last_saves.is_empty()
    }

    /// Since when that is so of the last one of `scope`.
    pub(super) fn unanswered_since(&self, scope: &Scope) -> Option<Instant> {
        self.last_saves.get(scope).map(|last| last.since)
    }

    /// The numbers of all of them.
    #[cfg(test)]
    pub(super) fn unanswered(&self) -> Vec<u64> {
        self.last_saves.values().map(|last| last.save).collect()
    }

    /// A session begins: whatever was handed over before it is not answered any more. (The app
    /// has kept it, and hands it over anew: [`App::stash_sent_drafts_for_restart`].)
    pub(in crate::app) fn no_answers_come(&mut self) {
        self.last_saves.clear();
    }

    /// Nor is what was handed over for `places`.
    pub(super) fn no_answer_to(&mut self, places: &[Scope]) {
        for scope in places {
            self.last_saves.remove(scope);
        }
    }

    /// The room is gone, and nothing that is said of its drafts counts any more.
    pub(super) fn no_answer_from(&mut self, room_id: &str) {
        self.last_saves.retain(|(room, _), _| room != room_id);
    }

    /// The file is to hold `draft` as well.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn keep_in_file(&mut self, owner: String, scope: Scope, draft: OfflineDraft) {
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
    pub(super) fn no_wait_for(&mut self, scope: &Scope) {
        if !self.file_is_last {
            self.file_changed |= self.file_waits.remove(scope).is_some();
        }
    }

    pub(in crate::app) fn mark_file_locked(&mut self) {
        self.file_locked = true;
    }

    #[cfg(not(target_family = "wasm"))]
    pub(in crate::app) fn clear_file_locked(&mut self) {
        self.file_locked = false;
    }

    pub(in crate::app) fn is_file_applied_for(&self, user_id: &str) -> bool {
        self.applied_file_owner.as_deref() == Some(user_id)
    }

    pub(super) fn prune_owner(&mut self, owner: &str) {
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

    pub(in crate::app) fn clear_owner_if_empty(&mut self) {
        self.by_owner.retain(|_, bucket| !bucket.is_empty());
        if self
            .active_owner
            .as_deref()
            .is_some_and(|owner| !self.by_owner.contains_key(owner))
        {
            self.active_owner = self.by_owner.keys().next().cloned();
        }
    }

    pub(super) fn record(&mut self, owner: Option<&str>, scope: Scope, draft: OfflineDraft) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        self.last_saves.remove(&scope);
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
    pub(super) fn is_new(&self, scope: &Scope) -> bool {
        self.store_is_new || self.came_back.contains(scope)
    }

    /// Whether it may be something that this run did not put there.
    pub(super) fn may_have_its_own(&self, scope: &Scope) -> bool {
        self.its_own != ItsOwn::Named || self.came_back.contains(scope)
    }

    /// The next login, of whichever account, has a new store. What it holds then nobody has
    /// seen: the texts that waited to be sent when the old session ended (`matrix::waited`). So
    /// every draft that is kept goes below what the new one has, and takes the place of
    /// nothing there; also those of the drafts file, whenever that is read
    /// ([`Self::with_file`]).
    pub(in crate::app) fn a_new_store_comes(&mut self) {
        self.store_is_new = true;
        self.its_own = ItsOwn::NotSaidYet;
        self.came_back.clear();
        self.note_heard = None;
        for store in self.new_stores.values_mut() {
            store.told.clear();
        }
        self.goes_below(|_| true);
    }

    /// The store there is cannot say where it has got drafts: there may be some anywhere.
    pub(super) fn drafts_came_back_somewhere(&mut self) {
        self.a_new_store_comes();
        self.its_own = ItsOwn::Anywhere;
    }

    /// A session begins, which has said before where drafts came back. Everywhere else its store
    /// has what this run puts there, and nothing else.
    pub(in crate::app) fn all_came_back(&mut self) {
        if self.its_own == ItsOwn::NotSaidYet {
            self.its_own = ItsOwn::Named;
        }
    }

    /// The store there is has got a draft for each of `places`, by the same way: so it is there
    /// as with a new one.
    pub(super) fn drafts_came_back(&mut self, places: Vec<Scope>) {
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
    pub(super) fn told_by_new_store(
        &mut self,
        owner: Option<&str>,
        scope: &Scope,
        text: &str,
        here: &str,
    ) {
        let Some(owner) = owner.filter(|_| self.is_new(scope)) else {
            return;
        };
        let its_own = self.may_have_its_own(scope);
        let kept = self.first(owner, scope).cloned();
        let store = self.new_stores.entry(owner.to_owned()).or_default();
        if !store.told.insert(scope.clone()) {
            return;
        }
        // (After its session was confirmed again it tells with it what this run put below, or that
        // alone.)
        let kept = kept.filter(|kept| !kept.is_empty());
        let without = kept.and_then(|kept| text.strip_suffix(kept.as_str())?.strip_suffix("\n\n"));
        let part = if its_own { without.unwrap_or(text) } else { "" };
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
    pub(super) fn as_told(&self, owner: &str, scope: &Scope) -> String {
        let held = self.held_by_new_stores(owner, scope);
        let first = self.first(owner, scope).map_or("", String::as_str);
        match holds(held, first) {
            true => held.to_owned(),
            false => above(held, first),
        }
    }

    /// Whether `text`, the draft of `scope`, is one that was told, and nobody has touched it.
    pub(super) fn is_as_told(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let first = self.first(owner, scope);
        first.is_some_and(|first| first == text)
            || !text.is_empty()
                && (self.held_by_new_stores(owner, scope) == text
                    || self.as_told(owner, scope) == text)
    }

    /// `text`, which the drafts file has for `scope`, with what stays of `untouched`, the draft
    /// there that nobody has touched. `below_stored`: what the file says, which speaks of the
    /// store of its time. Of a draft that new stores had a part in, only what this run kept from
    /// that one gives way.
    pub(super) fn with_file(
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
        let first = self.first(owner, scope).map_or("", String::as_str);
        let stays = match untouched.strip_suffix(first) {
            Some("") if !holds(held, first) => "",
            Some(above) if !first.is_empty() && !holds(held, first) => {
                above.strip_suffix("\n\n").unwrap_or(untouched)
            }
            _ => untouched,
        };
        joined(stays)
    }

    /// Whether `text` cannot take the place of what the store has for `scope`: something came
    /// back there that this run was not told, or that is not in `text`. (What it has put into a new
    /// store itself does not keep the drafts file from replacing it.)
    pub(super) fn stays_below(&self, owner: &str, scope: &Scope, text: &str) -> bool {
        let told = |store: &NewStore| store.told.contains(scope);
        let held = self.held_by_new_stores(owner, scope);
        self.may_have_its_own(scope)
            && (!self.new_stores.get(owner).is_some_and(told)
                || !held.is_empty() && !holds(text, held))
    }

    /// The store of `owner` is gone with its session: what was thought to be in it is to be
    /// kept like what never got there, and there is nothing left in it to delete. Nor does it
    /// count what its worker still says of it. (Of a store that stays it does.)
    fn store_is_gone(&mut self, owner: &str) {
        self.last_saves.clear();
        let mut gone = Vec::new();
        if let Some(bucket) = self.by_owner.get_mut(owner) {
            for (scope, draft) in std::mem::take(&mut bucket.resend_only) {
                bucket.dirty.entry(scope).or_insert(draft);
            }
            // (Where the store's own was not told, the user has only taken back what they typed.)
            let empty = bucket.dirty.iter();
            let empty = empty.filter(|(_, it)| it.text.is_empty() && !it.below_stored);
            gone.extend(empty.map(|(scope, _)| scope.clone()));
            bucket.dirty.retain(|_, draft| !draft.text.is_empty());
        }
        for scope in gone {
            self.is_gone(owner, scope);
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

    /// The user had sent or deleted what was told for `scope`, and nothing that is kept says so any
    /// more.
    fn is_gone(&mut self, owner: &str, scope: Scope) {
        let told = self.as_told(owner, &scope);
        let first = self.first_told.get_mut(owner);
        if let Some(first) = first.and_then(|first| first.get_mut(&scope)) {
            first.clear();
        }
        if !told.is_empty() {
            let store = self.new_stores.entry(owner.to_owned()).or_default();
            store.held.remove(&scope);
            store.shown.entry(scope).or_default().push(told);
        }
    }

    /// The store told `owner` `text` for `scope`, and of that only `unseen` counts as told: the user
    /// had written the rest before they saw it. The drafts file may have both as one text.
    pub(super) fn told_with_written(
        &mut self,
        owner: Option<&str>,
        scope: &Scope,
        text: &str,
        unseen: &str,
    ) {
        if let Some(owner) = self.whose_file_is_due(owner).filter(|_| text != unseen) {
            let store = self.new_stores.entry(owner.to_owned()).or_default();
            let shown = store.shown.entry(scope.clone()).or_default();
            shown.push(text.to_owned());
        }
    }

    /// The draft of `scope` that is kept for the next worker of `owner`.
    pub(super) fn kept(&self, owner: Option<&str>, scope: &Scope) -> Option<&String> {
        let bucket = self.by_owner.get(owner?)?;
        let draft = bucket.dirty.get(scope);
        let draft = draft.or_else(|| bucket.resend_only.get(scope));
        draft.map(|draft| &draft.text)
    }

    pub(super) fn remove_scope_for(&mut self, owner: Option<&str>, scope: &Scope) {
        let Some(owner) = owner.filter(|s| !s.is_empty()) else {
            return;
        };
        if let Some(bucket) = self.by_owner.get_mut(owner) {
            bucket.dirty.remove(scope);
            bucket.resend_only.remove(scope);
        }
        self.prune_owner(owner);
    }

    pub(super) fn dirty_contains(&self, owner: Option<&str>, scope: &Scope) -> bool {
        owner
            .and_then(|o| self.by_owner.get(o))
            .is_some_and(|b| b.dirty.contains_key(scope))
    }

    /// Whether a draft of `scope` is kept until its room is listed.
    pub(super) fn waits_for_room(&self, owner: Option<&str>, scope: &Scope) -> bool {
        owner
            .and_then(|o| self.by_owner.get(o))
            .is_some_and(|b| b.pending_restore.contains_key(scope))
    }

    pub(super) fn total_dirty(&self) -> usize {
        self.by_owner.values().map(|b| b.dirty.len()).sum()
    }

    /// The account a quit writes `pending-drafts.json` for: the logged-in one, else the
    /// last that recorded drafts, else any, of those with drafts to write.
    pub(super) fn quit_owner(&self, user_id: Option<&str>) -> Option<String> {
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

/// Window before a crash or session restart during which a sent `SaveDraft` might not
/// have finished reaching the SQLite store yet and is therefore included in
/// `pending-drafts.json` if the user quits while down. Older `SaveDraft`s from earlier
/// in the session are only kept in memory for reconnect re-sync, never written in plain
/// text on quit, unless the store has never answered to them.
const RECENT_SAVE_DRAFT_WINDOW: Duration = Duration::from_secs(10);

impl App {
    /// Moves drafts we sent via `SaveDraft` in this session into offline storage when
    /// the worker crashes or enters session error backoff, so a dropped `SaveDraft` is
    /// re-sent once the session reaches `LoggedIn`. Only drafts that the store has not
    /// answered to, or that were sent recently, enter `dirty` (eligible for
    /// `pending-drafts.json` on quit); older session drafts stay in memory only for
    /// reconnect re-sync.
    pub(in crate::app) fn stash_sent_drafts_for_restart(&mut self) {
        if self.is_demo() || self.explicit_logout {
            return;
        }
        let owner = self.user_id.as_deref();
        if owner.is_none() {
            return;
        }
        self.offline_drafts
            .written_before_the_file(owner, self.drafts.sent_by_us.keys());
        for (scope, sent_at) in std::mem::take(&mut self.drafts.sent_by_us) {
            if let Some(text) = self.drafts.stored.remove(&scope) {
                let draft = OfflineDraft {
                    text,
                    below_stored: !self.drafts.told.contains(&scope),
                };
                let is_unanswered = self.offline_drafts.unanswered_since(&scope).is_some();
                if is_unanswered || sent_at.elapsed() <= RECENT_SAVE_DRAFT_WINDOW {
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
    pub(in crate::app) fn stash_for_session_reset(&mut self, store_stays: bool) -> Vec<LastDraft> {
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
    pub(in crate::app) fn flush_offline_drafts(&mut self) {
        let Some(user_id) = self.user_id.clone().filter(|_| self.worker_live()) else {
            return;
        };
        if self.offline_drafts.is_file_applied_for(&user_id) {
            let bucket = self.offline_drafts.by_owner.entry(user_id.clone());
            let bucket = bucket.or_default();
            for (scope, draft) in &self.offline_drafts.file_waits {
                // (What is kept of it by now is newer.)
                if !bucket.dirty.contains_key(scope) {
                    let kept = bucket.resend_only.entry(scope.clone());
                    kept.or_insert_with(|| draft.clone());
                }
            }
        }
        self.show_offline_drafts(&user_id);
        self.hand_over_offline_drafts(&user_id);
    }

    /// The offline drafts of `user_id`, who has logged in, go into the conversations, once those
    /// are listed.
    pub(super) fn show_offline_drafts(&mut self, user_id: &str) {
        let Some(bucket) = self.offline_drafts.by_owner.get_mut(user_id) else {
            return;
        };
        for (scope, draft) in bucket.dirty.iter().chain(&bucket.resend_only) {
            if !draft.below_stored {
                // Newer than what the store holds, which the worker may tell yet.
                self.drafts.told.insert(scope.clone());
            }
            if self.rooms.is_empty() {
                let pending = bucket.pending_restore.entry(scope.clone());
                pending.or_insert_with(|| draft.text.clone());
            }
        }
    }

    /// Hands the live worker of `user_id` those of them that it does not have by now.
    pub(super) fn hand_over_offline_drafts(&mut self, user_id: &str) {
        let Some(bucket) = self.offline_drafts.by_owner.get_mut(user_id) else {
            return;
        };
        let mut drafts = std::mem::take(&mut bucket.resend_only);
        drafts.extend(std::mem::take(&mut bucket.dirty));
        for (scope, draft) in drafts {
            self.hand_to_store(scope, draft.text);
        }
        self.offline_drafts.prune_owner(user_id);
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
    pub(in crate::app) fn apply_pending_restored_drafts(&mut self) {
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
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(OfflineDrafts {
    active_owner,
    by_owner,
    applied_file_owner,
    file_read_for,
    file_waits,
    saves,
    last_saves,
    file_changed,
    file_is_written,
    file_due,
    first_told,
    file_is_last,
    store_is_new,
    its_own,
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
