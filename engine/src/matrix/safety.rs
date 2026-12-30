//! People & safety helpers: ignored users, content reporting, and user directory search.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use matrix_sdk::ruma::events::ignored_user_list::IgnoredUserListEventContent;
use matrix_sdk::ruma::{EventId, MxcUri, OwnedUserId, UserId};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use super::answer::{Missed, answer, answer_within, caught_within};
use super::own_lists::{self, Changed, List, NotChanged};
use super::{MatrixEvent, UserMatch};
use crate::rt::{self, JoinHandle, JoinSet};
use crate::text::{is_blank, sanitize_line};
use crate::time::Instant;

pub(super) type IgnoredSet = Arc<HashSet<OwnedUserId>>;

const USER_SEARCH_LIMIT: u64 = 10;
/// How long the sync gets to tell of a change to the ignore list that was made here.
pub(super) const LOCAL_IGNORE_GRACE: Duration = Duration::from_secs(10);
/// How often the server is asked for that list then, until it says what is on it.
const TRIES: u32 = 5;

/// Accepts only well-formed `mxc://server/id` URIs without whitespace or control chars.
pub(super) fn safe_mxc(uri: &MxcUri) -> Option<String> {
    let valid = uri
        .parts()
        .is_ok_and(|(server, id)| !matches!(server.as_str(), "" | "." | "..") && !id.is_empty());
    if !valid {
        return None;
    }
    let text = uri.to_string();
    (!text.contains(|c: char| c.is_control() || c.is_whitespace())).then_some(text)
}

pub(super) fn is_ignored_in(ignored: &watch::Receiver<IgnoredSet>, user: &UserId) -> bool {
    ignored.borrow().contains(user)
}

/// Where the ignore list has the people.
const IGNORED: &str = "ignored_users";

enum IgnoreOp {
    Set {
        request: u64,
        user_id: String,
        ignore: bool,
    },
    /// The sync gets answers again.
    SyncIsBack,
}

type Asked = Result<List, NotChanged>;

/// What was changed here and is still to come with the sync, and the question to the server that
/// takes its place if it does not come. The sync tells of a list only if that is another than the
/// last one, so it says nothing if another device has taken the change back before.
struct Recent {
    /// Who, and whether they are ignored now.
    changes: HashMap<OwnedUserId, bool>,
    /// When the server is asked who is ignored, unless the sync has told of all of them.
    ask_at: Option<Instant>,
    /// How long that is after a change; after a question without an answer it is twice as long
    /// each time.
    grace: Duration,
    /// The question on its way, beside everything else that is done here. Whatever is newer
    /// than it gives it up.
    question: JoinSet<Asked>,
    /// How many questions had no answer since the last change. After [`TRIES`] only the sync
    /// brings another one, when it is back after an outage; without one the list comes with the
    /// next change, or at the next start.
    unanswered: u32,
}

impl Recent {
    fn new(grace: Duration) -> Self {
        Self {
            changes: HashMap::new(),
            ask_at: None,
            grace,
            question: JoinSet::new(),
            unanswered: 0,
        }
    }

    /// `user` was changed here at `at`, and `now` are all who are ignored on the server.
    fn changed(
        &mut self,
        user: OwnedUserId,
        ignore: bool,
        now: &HashSet<OwnedUserId>,
        at: Instant,
    ) {
        self.has(now);
        self.changes.insert(user, ignore);
        self.ask_at = Some(at + self.grace);
    }

    /// `now` are all who are ignored on the server, as it has just said. If that says something
    /// else of somebody who was changed here before, another device has changed them since.
    fn has(&mut self, now: &HashSet<OwnedUserId>) {
        self.changes.retain(|who, was| now.contains(who) == *was);
        self.question = JoinSet::new();
        self.unanswered = 0;
        if self.changes.is_empty() {
            self.ask_at = None;
        }
    }

    /// Whether the sync, which says that `synced` are ignored, knows of all that was changed
    /// here. Then everything after that is newer.
    fn told_by(&mut self, synced: &HashSet<OwnedUserId>) -> bool {
        let mut changes = self.changes.iter();
        let all = changes.all(|(who, now)| synced.contains(who) == *now);
        if all {
            self.settle();
        }
        all
    }

    /// Nothing is to come any more.
    fn settle(&mut self) {
        self.changes.clear();
        self.ask_at = None;
        self.question = JoinSet::new();
        self.unanswered = 0;
    }

    /// Asks the server who is ignored. From here on the sync is believed again.
    fn ask(&mut self, client: &Client) {
        self.changes.clear();
        self.ask_at = None;
        self.question = JoinSet::new();
        let client = client.clone();
        self.question.spawn(async move {
            own_lists::now(&client, GlobalAccountDataEventType::IgnoredUserList).await
        });
    }

    /// The server's answer to that, which came at `at` (`None`: the question broke down). Gives
    /// the list, if it said what is on it.
    fn answered(&mut self, answer: Option<Asked>, at: Instant) -> Option<List> {
        let not = match answer {
            Some(Ok(list)) => {
                self.settle();
                return Some(list);
            }
            Some(Err(not)) => Some(not),
            None => None,
        };
        if not.is_some_and(|not| not.is_final()) {
            tracing::debug!("the server does not say who is ignored");
            self.settle();
            return None;
        }
        self.unanswered = self.unanswered.saturating_add(1);
        let pause = self.grace.saturating_mul(1 << self.unanswered.min(TRIES));
        self.ask_at = (self.unanswered < TRIES).then(|| at + pause);
        tracing::debug!(
            unanswered = self.unanswered,
            "the server could not be asked who is ignored"
        );
        None
    }

    /// The sync gets answers again at `at`: a question that had none is put once more, and so is
    /// one that is still on its way since before.
    fn sync_is_back(&mut self, at: Instant) {
        if self.unanswered > 0 || !self.question.is_empty() {
            self.question = JoinSet::new();
            self.ask_at = Some(at);
        }
    }
}

/// Keeps the session's `m.ignored_user_list` cached for all worker subsystems and makes the
/// changes to it one after the other (see [`own_lists`]).
pub(super) struct IgnoreTracker {
    rx: watch::Receiver<IgnoredSet>,
    ops: UnboundedSender<IgnoreOp>,
    task: JoinHandle<()>,
}

async fn read_ignored_content(client: &Client) -> matrix_sdk::Result<IgnoredUserListEventContent> {
    let Some(raw) = client
        .account()
        .account_data::<IgnoredUserListEventContent>()
        .await?
    else {
        return Ok(IgnoredUserListEventContent::default());
    };
    Ok(raw.deserialize().unwrap_or_else(|err| {
        tracing::debug!(why = %crate::logsafe::kind(&err), "could not deserialize ignored user list");
        IgnoredUserListEventContent::default()
    }))
}

/// The changes of the account's ignore list for the tracker's loop, polled only when they
/// woke: an eyeball subscriber, which keeps a waker on every poll that finds nothing new
/// until the list changes, so the loop's turns for the user's own changes left it one
/// each (`wakers`).
fn ignore_list_changes(
    client: &Client,
) -> crate::wakers::Woken<impl futures::Stream<Item = Vec<OwnedUserId>> + use<>> {
    crate::wakers::Woken::new(client.subscribe_to_ignore_user_list_changes())
}

impl IgnoreTracker {
    /// To be started before the sync: what the first answer says of the list is heard of.
    /// `grace`: [`LOCAL_IGNORE_GRACE`], or less in a test.
    pub(super) async fn start(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        grace: Duration,
    ) -> Self {
        // (Here, not in the task: that has its first turn whenever it has.)
        let mut changes = Some(ignore_list_changes(&client));
        let initial = match read_ignored_content(&client).await {
            Ok(content) => content,
            Err(err) => {
                tracing::debug!(why = %crate::logsafe::kind(&err), "could not read initial ignored user list");
                IgnoredUserListEventContent::default()
            }
        };
        let initial_set: HashSet<OwnedUserId> = initial.ignored_users.keys().cloned().collect();
        let _ = events.send(MatrixEvent::IgnoredUsers(sorted_ids(&initial_set)));
        let (tx, rx) = watch::channel(Arc::new(initial_set));
        let (ops, mut op_rx) = unbounded_channel::<IgnoreOp>();

        let task = rt::spawn(async move {
            let mut recent = Recent::new(grace);
            let mut panics = 0usize;

            loop {
                let run_once = async {
                    let mut stream = changes
                        .take()
                        .unwrap_or_else(|| ignore_list_changes(&client));
                    loop {
                        tokio::select! {
                            op = op_rx.recv() => {
                                let Some(op) = op else { break };
                                handle_ignore_op(
                                    &client,
                                    &events,
                                    &tx,
                                    &mut recent,
                                    op,
                                    super::requests::STEP,
                                )
                                .await;
                            }
                            sync_list = futures::StreamExt::next(&mut stream) => {
                                let Some(ids) = sync_list else { break };
                                let synced: HashSet<OwnedUserId> = ids.into_iter().collect();
                                // If not, it was on its way before a change made here was, and
                                // that one is still to come. (Or another device has changed the
                                // same by now, and nothing comes: then the server is asked.)
                                if recent.told_by(&synced) {
                                    show_ignored(&events, &tx, synced);
                                }
                            }
                            () = rt::until(recent.ask_at) => recent.ask(&client),
                            Some(answer) = recent.question.join_next() => {
                                let list = recent.answered(answer.ok(), Instant::now());
                                if let Some(list) = list {
                                    show_ignored(&events, &tx, ignored_in(&list));
                                }
                            }
                        }
                    }
                };
                match crate::reply_guard::run_guarded_step(
                    "safety::ignore_tracker",
                    &mut panics,
                    run_once,
                )
                .await
                {
                    crate::reply_guard::StepOutcome::Ok
                    | crate::reply_guard::StepOutcome::Exhausted => break,
                    crate::reply_guard::StepOutcome::Recovered => {}
                }
            }
        });

        Self { rx, ops, task }
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<IgnoredSet> {
        self.rx.clone()
    }

    pub(super) fn set(&self, request: u64, user_id: String, ignore: bool) {
        let _ = self.ops.send(IgnoreOp::Set {
            request,
            user_id,
            ignore,
        });
    }

    /// The sync gets answers again, after none came for a while or it was started anew.
    pub(super) fn sync_is_back(&self) {
        let _ = self.ops.send(IgnoreOp::SyncIsBack);
    }

    pub(super) fn stop(self) {
        drop(self);
    }
}

impl Drop for IgnoreTracker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `ignored` are ignored from now on, if they were not before.
fn show_ignored(
    events: &crate::matrix::MatrixEventTx,
    tx: &watch::Sender<IgnoredSet>,
    ignored: HashSet<OwnedUserId>,
) {
    if **tx.borrow() == ignored {
        return;
    }
    let ids = sorted_ids(&ignored);
    let _ = tx.send(Arc::new(ignored));
    let _ = events.send(MatrixEvent::IgnoredUsers(ids));
}

/// One change of the ignore list; `budget` bounds all of it.
async fn handle_ignore_op(
    client: &Client,
    events: &crate::matrix::MatrixEventTx,
    tx: &watch::Sender<IgnoredSet>,
    recent: &mut Recent,
    op: IgnoreOp,
    budget: Duration,
) {
    let (request, user_id, ignore) = match op {
        IgnoreOp::Set {
            request,
            user_id,
            ignore,
        } => (request, user_id, ignore),
        IgnoreOp::SyncIsBack => return recent.sync_is_back(Instant::now()),
    };
    let Ok(parsed) = OwnedUserId::try_from(user_id.as_str()) else {
        let _ = events.send(MatrixEvent::IgnoreResult {
            request,
            user_id,
            ignored: ignore,
            result: Err("Invalid Matrix user ID".to_owned()),
        });
        return;
    };
    if ignore && client.user_id() == Some(parsed.as_ref()) {
        let _ = events.send(MatrixEvent::IgnoreResult {
            request,
            user_id,
            ignored: true,
            result: Err("You cannot ignore your own account".to_owned()),
        });
        return;
    }

    let edit = |list: &mut List| {
        let ignored = list
            .entry(IGNORED)
            .or_insert_with(|| List::new().into())
            .as_object_mut()?;
        if ignore {
            ignored
                .entry(parsed.as_str())
                .or_insert_with(|| List::new().into());
        } else {
            ignored.remove(parsed.as_str());
        }
        Some(())
    };
    let kind = GlobalAccountDataEventType::IgnoredUserList;
    let change = own_lists::change(client, kind, edit);
    let whom = (parsed.clone(), ignore);
    let result = carry_out(change, events, tx, recent, whom, budget).await;
    let _ = events.send(MatrixEvent::IgnoreResult {
        request,
        user_id,
        ignored: ignore,
        result,
    });
}

/// Does `change`, after which the person is ignored or no more, and shows the list as it is then.
///
/// It is one in a queue: a server that asks for minutes of patience holds up the changes behind
/// it no longer than `budget`, and a panic is no more than the failure of this one.
async fn carry_out(
    change: impl Future<Output = Result<Changed, NotChanged>>,
    events: &crate::matrix::MatrixEventTx,
    tx: &watch::Sender<IgnoredSet>,
    recent: &mut Recent,
    (person, ignore): (OwnedUserId, bool),
    budget: Duration,
) -> Result<(), String> {
    let changed = caught_within(
        "safety::ignore",
        budget,
        |missed| match missed {
            Missed::Panicked => Err("something went wrong on this device".to_owned()),
            Missed::Late => Err(super::requests::TOO_SLOW.to_owned()),
        },
        async { change.await.map_err(|not| not.told()) },
    )
    .await?;
    let next = ignored_in(&changed.list);
    if changed.sent {
        recent.changed(person, ignore, &next, Instant::now());
    } else {
        recent.has(&next);
    }
    let ids = sorted_ids(&next);
    let _ = tx.send(Arc::new(next));
    let _ = events.send(MatrixEvent::IgnoredUsers(ids));
    Ok(())
}

/// Who is on the ignore list.
fn ignored_in(list: &List) -> HashSet<OwnedUserId> {
    let ignored = list.get(IGNORED).and_then(serde_json::Value::as_object);
    let ids = ignored.into_iter().flat_map(List::keys);
    ids.filter_map(|id| OwnedUserId::try_from(id.as_str()).ok())
        .collect()
}

fn sorted_ids(users: &HashSet<OwnedUserId>) -> Vec<String> {
    let mut ids: Vec<String> = users.iter().map(|id| id.to_string()).collect();
    ids.sort();
    ids
}

/// Reports a message to the server's administrators, and tells what came of it.
pub(super) fn report_content(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    room_id: String,
    event_id: String,
    reason: Option<String>,
) -> impl Future<Output = ()> {
    answer(
        "session::report_content",
        events,
        MatrixEvent::ReportResult,
        Err("Reporting the message failed unexpectedly.".to_owned()),
        async move { report_within(&client, &room_id, &event_id, reason, super::requests::STEP).await },
    )
}

/// A report, given up after `budget`: the popup waits on it, and the browser's SDK
/// bounds no request.
async fn report_within(
    client: &Client,
    room_id: &str,
    event_id: &str,
    reason: Option<String>,
    budget: Duration,
) -> Result<(), String> {
    async {
        let room = super::left::known_room(client, room_id)
            .map_err(|_| "Room is no longer available".to_owned())?;
        let event_id = EventId::parse(event_id).map_err(|err| format!("{err:#}"))?;
        let clean_reason = reason.and_then(|text| {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        rt::timeout(budget, room.report_content(event_id, clean_reason))
            .await
            .map_err(|_| super::requests::TOO_SLOW.to_owned())?
            .map(|_| ())
            .map_err(|err| format!("{err:#}"))
    }
    .await
}

pub(super) struct UserSearcher {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    task: Option<JoinHandle<()>>,
    /// How long a search may take: the popup says "Searching…" until it is answered,
    /// and the browser's SDK bounds no request.
    budget: Duration,
}

impl UserSearcher {
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            task: None,
            budget: super::requests::STEP,
        }
    }

    pub(super) fn start(&mut self, generation: u64, query: String) {
        self.cancel();
        let trimmed = query.trim().to_owned();
        if trimmed.is_empty() {
            let _ = self.events.send(MatrixEvent::UserSearchResults {
                generation,
                results: Vec::new(),
                more: false,
            });
            return;
        }
        let client = self.client.clone();
        let ignored = self.ignored.clone();
        let search = async move {
            let response = match client.search_users(&trimmed, USER_SEARCH_LIMIT).await {
                Ok(response) => response,
                Err(err) => {
                    // User directory may be disabled on the homeserver; degrade silently.
                    tracing::debug!(why = %crate::logsafe::kind(&err), generation, "user directory search failed");
                    return (Vec::new(), false);
                }
            };
            // By what the server gave, not by what is left of it below: it was asked for no
            // more than that. (Some servers fill the list and do not say that it was cut.)
            let more = response.limited || response.results.len() as u64 >= USER_SEARCH_LIMIT;
            let results = response
                .results
                .into_iter()
                .filter(|user| !is_ignored_in(&ignored, &user.user_id))
                .map(|user| UserMatch {
                    user_id: user.user_id.to_string(),
                    display_name: user
                        .display_name
                        .map(|name| sanitize_line(&name))
                        .filter(|name| !is_blank(name)),
                    avatar: user.avatar_url.as_deref().and_then(safe_mxc),
                })
                .collect();
            (results, more)
        };
        // Without a result nobody is found: the popup stops saying "Searching…", and an address
        // typed in full is still taken.
        self.task = Some(rt::spawn(answer_within(
            "safety::user_search",
            self.budget,
            self.events.clone(),
            move |(results, more)| MatrixEvent::UserSearchResults {
                generation,
                results,
                more,
            },
            |_| (Vec::new(), false),
            search,
        )));
    }

    pub(super) fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    pub(super) fn stop(&mut self) {
        self.cancel();
    }
}

impl Drop for UserSearcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
