//! People & safety helpers: ignored users, content reporting, and user directory search.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use matrix_sdk::ruma::events::ignored_user_list::IgnoredUserListEventContent;
use matrix_sdk::ruma::{EventId, MxcUri, OwnedUserId, RoomId, UserId};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use super::own_lists::{self, List, NotChanged};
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
    // In a queue: a server that asks for minutes of patience holds up the changes behind
    // this one no longer than the budget.
    let kind = GlobalAccountDataEventType::IgnoredUserList;
    let changed = rt::timeout(budget, own_lists::change(client, kind, edit))
        .await
        .map_or_else(
            |_| Err(super::requests::TOO_SLOW.to_owned()),
            |changed| changed.map_err(|not| not.told()),
        );
    let result = changed.map(|changed| {
        let next = ignored_in(&changed.list);
        if changed.sent {
            recent.changed(parsed, ignore, &next, Instant::now());
        } else {
            recent.has(&next);
        }
        let ids = sorted_ids(&next);
        let _ = tx.send(Arc::new(next));
        let _ = events.send(MatrixEvent::IgnoredUsers(ids));
    });
    let _ = events.send(MatrixEvent::IgnoreResult {
        request,
        user_id,
        ignored: ignore,
        result,
    });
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

pub(super) async fn report_content(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    room_id: String,
    event_id: String,
    reason: Option<String>,
) {
    let outcome = report_within(&client, &room_id, &event_id, reason, super::requests::STEP).await;
    let _ = events.send(MatrixEvent::ReportResult(outcome));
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
        let room_id = RoomId::parse(room_id).map_err(|err| format!("{err:#}"))?;
        let event_id = EventId::parse(event_id).map_err(|err| format!("{err:#}"))?;
        let room = client
            .get_room(&room_id)
            .ok_or_else(|| "Room is no longer available".to_owned())?;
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
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let budget = self.budget;
        self.task = Some(rt::spawn(run_guarded_user_search(
            generation,
            events.clone(),
            async move {
                let search = client.search_users(&trimmed, USER_SEARCH_LIMIT);
                let mut more = false;
                let results = match rt::timeout(budget, search).await {
                    Ok(Ok(response)) => {
                        // By what the server gave, not by what is left of it below: it was
                        // asked for no more than that. (Some servers fill the list and do
                        // not say that it was cut.)
                        more =
                            response.limited || response.results.len() as u64 >= USER_SEARCH_LIMIT;
                        response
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
                            .collect()
                    }
                    Ok(Err(err)) => {
                        // User directory may be disabled on the homeserver; degrade silently.
                        tracing::debug!(why = %crate::logsafe::kind(&err), generation, "user directory search failed");
                        Vec::new()
                    }
                    // As a failure: the popup stops saying "Searching…", and an address
                    // typed in full is still taken.
                    Err(_) => {
                        tracing::debug!(
                            why = super::requests::TOO_SLOW,
                            generation,
                            "user directory search failed"
                        );
                        Vec::new()
                    }
                };
                let _ = events.send(MatrixEvent::UserSearchResults {
                    generation,
                    results,
                    more,
                });
            },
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

/// Panic-guarded wrapper for user directory search so a panic finishes the loading state
/// with empty results instead of spinning forever.
async fn run_guarded_user_search(
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("safety::user_search", work, move || {
        let _ = events.send(MatrixEvent::UserSearchResults {
            generation,
            results: Vec::new(),
            more: false,
        });
    })
    .await;
}

impl Drop for UserSearcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{MxcUri, RoomId};

    use serde_json::json;

    use super::*;
    use crate::matrix::own_lists::testing::Account;
    use crate::matrix::spaces::fake::{self, Reply};
    use crate::matrix::{ManageCmd, ManageEvent, MatrixCmd, spawn};
    use crate::paths::Paths;

    /// The ignore list keeps no waker for the tracker's turns for the user's own changes,
    /// as eyeball's `Subscriber` kept one each.
    #[tokio::test]
    async fn the_ignore_list_keeps_no_waker_for_turns_of_the_tracker_it_did_not_wake() {
        use crate::wakers::testing::kept_over_turns;

        let client = crate::matrix::left::testing::Server::default()
            .client()
            .await;
        let mut bare = client.subscribe_to_ignore_user_list_changes();
        assert!(
            kept_over_turns(&mut bare, 50) >= 50,
            "as the SDK hands it out"
        );
        let mut changes = ignore_list_changes(&client);
        assert_eq!(kept_over_turns(&mut changes, 50), 0);
        assert!(
            changes.kept() <= 1,
            "the list kept {} wakers",
            changes.kept()
        );
    }

    /// A change of the ignore list and a report the server never answers are given up
    /// after their budget and told: the ignore queue waited on (and every change behind
    /// it), and in the browser so did the report's popup, for ever.
    #[tokio::test]
    async fn an_ignore_and_a_report_the_server_never_answers_are_told_as_too_slow() {
        let room = "!r:localhost";
        let server = fake::Server::answering(
            serde_json::json!({ "join": { room: fake::joined(false, vec![]) } }),
            Box::new(|request| {
                (request.method == "PUT" && request.path.contains("/account_data/")
                    || request.path.contains("/report/"))
                .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let (events, mut shown) = crate::matrix::matrix_event_channel();
        let (tx, _rx) = watch::channel(IgnoredSet::default());
        let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
        let op = IgnoreOp::Set {
            request: 7,
            user_id: "@bob:localhost".to_owned(),
            ignore: true,
        };
        let short = Duration::from_millis(300);
        let ignored = tokio::time::timeout(
            Duration::from_secs(5),
            handle_ignore_op(&client, &events, &tx, &mut recent, op, short),
        )
        .await;
        assert!(ignored.is_ok(), "the ignore queue waited on");
        let Ok(MatrixEvent::IgnoreResult {
            request: 7,
            result: Err(why),
            ..
        }) = shown.try_recv()
        else {
            panic!("not told");
        };
        assert_eq!(why, "the server did not answer in time");

        let reported = tokio::time::timeout(
            Duration::from_secs(5),
            report_within(&client, room, "$e:localhost", None, short),
        )
        .await
        .expect("the report waited on");
        assert_eq!(
            reported,
            Err("the server did not answer in time".to_owned())
        );
    }

    const LIST: &str = "m.ignored_user_list";
    const BOB: &str = "@bob:localhost";
    const CAROL: &str = "@carol:localhost";
    const DAVE: &str = "@dave:localhost";

    /// Gives `changes` to the tracker, all at once, and says what came of each.
    async fn after(account: &Account, changes: &[(&str, bool)]) -> Vec<Result<(), String>> {
        let client = crate::matrix::spaces::fake::client(&account.server).await;
        let (events, mut shown) = crate::matrix::matrix_event_channel();
        let tracker = IgnoreTracker::start(client, events, LOCAL_IGNORE_GRACE).await;
        for &(user, ignore) in changes {
            tracker.set(1, user.to_owned(), ignore);
        }
        let mut told = Vec::new();
        while told.len() < changes.len() {
            let next = tokio::time::timeout(Duration::from_secs(20), shown.recv()).await;
            if let MatrixEvent::IgnoreResult { result, .. } = next.unwrap().unwrap() {
                told.push(result);
            }
        }
        told
    }

    /// Another device has changed the list since the last sync, or no sync has brought it yet,
    /// as just after a login: who is on it stays, and so does what this client knows nothing
    /// of.
    #[tokio::test]
    async fn ignoring_somebody_keeps_everybody_who_is_ignored_already() {
        let now = json!({
            "ignored_users": { "@bob:localhost": {}, "@carol:localhost": { "since": 5 } },
            "org.example.kept": [1],
        });
        let behind = json!({ "ignored_users": { "@bob:localhost": {} } });
        for synced in [None, Some(behind)] {
            let list = Reply::Json(now.to_string());
            let account = Account::new(LIST, json!({}), synced.clone(), list).await;
            let told = after(&account, &[("@dave:localhost", true)]).await;
            assert_eq!(told, [Ok(())]);
            let mut expected = now.clone();
            expected["ignored_users"]["@dave:localhost"] = json!({});
            assert_eq!(account.sent(), [expected], "after a sync with {synced:?}");
        }
    }

    #[tokio::test]
    async fn changes_of_the_ignore_list_right_after_each_other_all_hold() {
        let none = own_lists::testing::none_there();
        let account = Account::new(LIST, json!({}), None, none).await;
        let changes = [
            ("@bob:localhost", true),
            ("@carol:localhost", true),
            ("@bob:localhost", false),
            ("@dave:localhost", true),
            // It is so already.
            ("@carol:localhost", true),
        ];
        let told = after(&account, &changes).await;
        assert!(told.iter().all(Result::is_ok), "{told:?}");
        let sent = account.sent();
        let expected = json!({ "@carol:localhost": {}, "@dave:localhost": {} });
        assert_eq!(sent.last().unwrap()["ignored_users"], expected);
        assert_eq!(sent.len(), 4);
    }

    /// The ignore list as this app shows it, as the server has it and as the sync tells of it.
    /// Another device changes it, too.
    struct Devices {
        client: Client,
        tracker: IgnoreTracker,
        events: crate::matrix::MatrixEventRx,
        list: Arc<Mutex<serde_json::Value>>,
        told: Arc<Mutex<serde_json::Value>>,
        /// What the server says instead of what is on the list, one after the other.
        instead: Arc<Mutex<VecDeque<Reply>>>,
        server: fake::Server,
    }

    /// How often `server` was asked who is ignored.
    fn asked_for_the_list(server: &fake::Server) -> usize {
        let requests = server.requests().into_iter();
        let asked = requests.filter(|r| r.method == "GET" && r.path.ends_with(LIST));
        asked.count()
    }

    fn no(status: u16) -> Reply {
        Reply::Status(status, r#"{"errcode":"M_UNKNOWN","error":""}"#.to_owned())
    }

    fn ignoring(who: &[&str]) -> serde_json::Value {
        let ignored = who.iter().map(|&user| (user.to_owned(), json!({})));
        json!({ "ignored_users": ignored.collect::<List>() })
    }

    impl Devices {
        async fn new(grace: Duration) -> Self {
            let list = Arc::new(Mutex::new(ignoring(&[])));
            let told = Arc::new(Mutex::new(ignoring(&[])));
            let instead = Arc::new(Mutex::new(VecDeque::new()));
            let syncs = AtomicUsize::new(0);
            let (has, tells, says) = (list.clone(), told.clone(), instead.clone());
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    if request.path.ends_with("/sync") {
                        let content = tells.lock().unwrap().clone();
                        let answer = json!({
                            "next_batch": format!("s{}", syncs.fetch_add(1, Ordering::SeqCst)),
                            "account_data": { "events": [{ "type": LIST, "content": content }] },
                        });
                        return Some(Reply::Json(answer.to_string()));
                    }
                    if !request.path.ends_with(LIST) {
                        return None;
                    }
                    let mut list = has.lock().unwrap();
                    if request.method == "PUT" {
                        *list = serde_json::from_str(&request.body).unwrap();
                        return None;
                    }
                    let instead = says.lock().unwrap().pop_front();
                    instead.or_else(|| Some(Reply::Json(list.to_string())))
                }),
            )
            .await;
            let client = fake::impatient_client(&server, Duration::from_secs(60)).await;
            let (sender, events) = crate::matrix::matrix_event_channel();
            let tracker = IgnoreTracker::start(client.clone(), sender, grace).await;
            Self {
                client,
                tracker,
                events,
                list,
                told,
                instead,
                server,
            }
        }

        /// A change made here.
        async fn here(&mut self, user: &str, ignore: bool) {
            self.tracker.set(1, user.to_owned(), ignore);
            loop {
                let next = tokio::time::timeout(Duration::from_secs(20), self.events.recv());
                if let MatrixEvent::IgnoreResult { result, .. } = next.await.unwrap().unwrap() {
                    return assert_eq!(result, Ok(()));
                }
            }
        }

        /// Waits until the server was asked `times` times what is on the list.
        async fn asked(&self, times: usize) {
            let asked = async {
                while asked_for_the_list(&self.server) < times {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let asked = tokio::time::timeout(Duration::from_secs(20), asked).await;
            asked.expect("it was not asked for");
        }

        /// Another device has made it `who`.
        fn elsewhere(&self, who: &[&str]) {
            *self.list.lock().unwrap() = ignoring(who);
        }

        /// An answer of the sync that says it is `who`. (Those before it were heard of by then:
        /// this one comes over the network.)
        async fn sync(&self, who: &[&str]) {
            *self.told.lock().unwrap() = ignoring(who);
            let settings = SyncSettings::default();
            self.client.sync_once(settings).await.unwrap();
        }

        /// Whether the app shows `who`, now or within half of [`LOCAL_IGNORE_GRACE`].
        async fn shows(&self, who: &[&str]) -> bool {
            let who = who.iter().map(|&user| user.try_into().unwrap()).collect();
            let mut shown = self.tracker.subscribe();
            let there = shown.wait_for(|ignored| **ignored == who);
            let there = tokio::time::timeout(LOCAL_IGNORE_GRACE / 2, there).await;
            there.is_ok()
        }
    }

    /// The sync has told of what was changed here: from then on it is newer.
    #[tokio::test]
    async fn an_ignore_that_the_sync_told_of_can_be_taken_back_elsewhere_right_after() {
        for ignore in [true, false] {
            let mut devices = Devices::new(LOCAL_IGNORE_GRACE).await;
            let (ours, theirs): (&[&str], &[&str]) = if ignore {
                (&[BOB], &[])
            } else {
                devices.elsewhere(&[BOB]);
                devices.sync(&[BOB]).await;
                (&[], &[BOB])
            };
            devices.here(BOB, ignore).await;
            devices.sync(ours).await;
            devices.elsewhere(theirs);
            devices.sync(theirs).await;
            assert!(devices.shows(theirs).await, "ignored here: {ignore}");
        }
    }

    /// Changing somebody else here shows that another device has taken the first change back.
    #[tokio::test]
    async fn an_ignore_taken_back_elsewhere_keeps_no_later_change_from_being_shown() {
        let mut devices = Devices::new(LOCAL_IGNORE_GRACE).await;
        devices.here(BOB, true).await;
        devices.elsewhere(&[CAROL]);
        devices.here(DAVE, true).await;
        assert!(devices.shows(&[CAROL, DAVE]).await);
        let last = [CAROL, DAVE, "@erin:localhost"];
        devices.elsewhere(&last);
        devices.sync(&last).await;
        assert!(devices.shows(&last).await);
    }

    /// The sync tells of each of them only after the last was made.
    #[tokio::test]
    async fn an_ignore_that_is_changed_again_and_again_ends_as_it_was_left() {
        for changes in [&[true, false, true][..], &[true, false, true, false]] {
            let mut devices = Devices::new(LOCAL_IGNORE_GRACE).await;
            for &ignore in changes {
                devices.here(BOB, ignore).await;
            }
            let list = |ignore: bool| if ignore { &[BOB][..] } else { &[] };
            for &ignore in changes {
                devices.sync(list(ignore)).await;
            }
            let last = list(*changes.last().unwrap());
            // The same once more: the tracker has had its turn after the one before.
            devices.sync(last).await;
            let ignored = devices.tracker.subscribe().borrow().clone();
            assert_eq!(sorted_ids(&ignored), last, "{changes:?}");
        }
    }

    /// Another device has changed the same before the sync told of the change made here: then it
    /// tells of both at once, or of nothing where they cancel out. The server is asked, and once
    /// more if it did not say.
    #[tokio::test]
    async fn an_ignore_that_the_sync_never_tells_of_is_asked_for() {
        let short = Duration::from_millis(100);
        for theirs in [&[][..], &[CAROL]] {
            for instead in [None, Some(no(500))] {
                let mut devices = Devices::new(short).await;
                devices.here(BOB, true).await;
                devices.elsewhere(theirs);
                let failed = instead.is_some();
                devices.instead.lock().unwrap().extend(instead);
                devices.sync(theirs).await;
                let shown = devices.shows(theirs).await;
                assert!(shown, "{theirs:?}, failed once: {failed}");
            }
        }
    }

    fn people<const N: usize>(who: [&str; N]) -> HashSet<OwnedUserId> {
        who.map(|user| user.try_into().unwrap()).into()
    }

    #[tokio::test]
    async fn an_ignore_that_the_sync_told_of_is_not_asked_for() {
        let [bob, carol] = [BOB, CAROL].map(|user| OwnedUserId::try_from(user).unwrap());
        let now = Instant::now();
        let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
        recent.changed(bob, true, &people([BOB]), now);
        recent.changed(carol, true, &people([BOB, CAROL]), now);
        assert!(!recent.told_by(&people([BOB])));
        assert_eq!(recent.ask_at, Some(now + LOCAL_IGNORE_GRACE));
        assert!(recent.told_by(&people([BOB, CAROL])));
        assert_eq!(recent.ask_at, None);
        // One that is on its way has nothing to say any more.
        recent.question.spawn(std::future::pending());
        assert!(recent.told_by(&people([CAROL])));
        assert!(recent.question.is_empty());
    }

    /// Less and less often, and after the last time only when the sync is back after an outage.
    #[tokio::test]
    async fn who_is_ignored_is_asked_for_five_times_and_once_more_after_an_outage() {
        let started = Instant::now();
        let mut recent = Recent::new(Duration::from_secs(10));
        // While nothing is open, the sync comes and goes without a question.
        recent.sync_is_back(started);
        assert_eq!(recent.ask_at, None);
        recent.changed(BOB.try_into().unwrap(), true, &people([BOB]), started);
        recent.sync_is_back(started);
        let mut asked = Vec::new();
        while let Some(at) = recent.ask_at.take() {
            asked.push(at.duration_since(started).as_secs());
            assert!(recent.answered(Some(Err(NotChanged::Late)), at).is_none());
        }
        assert_eq!(asked, [10, 30, 70, 150, 310]);
        for _ in 0..2 {
            let at = started + Duration::from_secs(1000);
            recent.sync_is_back(at);
            assert_eq!(recent.ask_at.take(), Some(at));
            // One that is still on its way since before is given up for it.
            recent.question.spawn(std::future::pending());
            recent.sync_is_back(at);
            assert!(recent.question.is_empty());
            assert_eq!(recent.ask_at.take(), Some(at));
            assert!(recent.answered(None, at).is_none());
            assert_eq!(recent.ask_at, None);
        }
        // A new change begins anew.
        recent.changed(BOB.try_into().unwrap(), false, &people([]), started);
        assert_eq!(recent.unanswered, 0);
        assert!(recent.ask_at.is_some());
        assert!(recent.answered(Some(Ok(List::new())), started).is_some());
        recent.sync_is_back(started);
        assert_eq!(recent.ask_at, None);
    }

    /// Asked again, it would say the same. An error of its own, or too many requests, can pass.
    #[tokio::test]
    async fn a_server_that_refuses_to_say_who_is_ignored_is_not_asked_again() {
        let list = || GlobalAccountDataEventType::IgnoredUserList;
        let odd = own_lists::testing::unreadable().remove(0);
        for (reply, again) in [
            (no(403), false),
            (no(400), false),
            (odd, false),
            (own_lists::testing::too_long(), false),
            (no(429), true),
            (no(500), true),
            (no(503), true),
            (Reply::Cut, true),
        ] {
            let devices = Devices::new(LOCAL_IGNORE_GRACE).await;
            devices.instead.lock().unwrap().push_back(reply.clone());
            let answer = own_lists::now(&devices.client, list()).await;
            let what = match reply {
                Reply::Status(status, _) => status.to_string(),
                Reply::Cut => "cut".to_owned(),
                _ => "a list".to_owned(),
            };
            assert!(answer.is_err(), "{what}");
            let now = Instant::now();
            let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
            assert!(recent.answered(Some(answer), now).is_none());
            assert_eq!(recent.ask_at.is_some(), again, "{what}");
            assert_eq!(recent.unanswered > 0, again, "{what}");
        }
    }

    /// The answer tells of the time before the change.
    #[tokio::test]
    async fn an_answer_from_before_a_change_does_not_count() {
        let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
        let (tell, told) = tokio::sync::oneshot::channel();
        recent.question.spawn(async move {
            let _ = tell.send(());
            Ok(List::new())
        });
        told.await.unwrap();
        recent.changed(
            BOB.try_into().unwrap(),
            true,
            &people([BOB]),
            Instant::now(),
        );
        assert!(recent.question.join_next().await.is_none());
    }

    /// The server takes its time to say who is ignored, and the user changes somebody else
    /// meanwhile. What it says after that is from before the change.
    #[tokio::test]
    async fn a_change_does_not_wait_for_the_question_who_is_ignored() {
        let mut devices = Devices::new(Duration::from_millis(1)).await;
        let held = Arc::new(tokio::sync::Semaphore::new(0));
        // The first question is for the change itself.
        let answer = Reply::Held(held.clone(), ignoring(&[]).to_string());
        let list = Reply::Json(ignoring(&[]).to_string());
        devices.instead.lock().unwrap().extend([list, answer]);
        devices.here(BOB, true).await;
        devices.asked(2).await;
        let change = tokio::time::timeout(Duration::from_secs(5), devices.here(CAROL, true));
        change.await.expect("the change waits for the question");
        assert!(devices.shows(&[BOB, CAROL]).await);
        held.add_permits(1);
        // (It is asked once more, for this change.)
        devices.asked(4).await;
        devices.sync(&[BOB, CAROL]).await;
        assert!(devices.shows(&[BOB, CAROL]).await);
    }

    /// It was so already: the sync has nothing to tell of it. What the server says is on the
    /// list is taken over all the same.
    #[tokio::test]
    async fn an_ignore_that_changes_nothing_is_not_asked_for() {
        let devices = Devices::new(LOCAL_IGNORE_GRACE).await;
        devices.elsewhere(&[CAROL, DAVE]);
        // Bob was ignored here, and another device has taken that back since.
        for before in [&[][..], &[BOB]] {
            for (user, ignore) in [(CAROL, true), (BOB, false)] {
                let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
                for &user in before {
                    let user = user.try_into().unwrap();
                    recent.changed(user, true, &people([BOB]), Instant::now());
                }
                let (events, _told) = crate::matrix::matrix_event_channel();
                let (shown, _kept) = watch::channel(IgnoredSet::default());
                let user_id = user.to_owned();
                let op = IgnoreOp::Set {
                    request: 1,
                    user_id,
                    ignore,
                };
                let budget = Duration::from_secs(20);
                handle_ignore_op(&devices.client, &events, &shown, &mut recent, op, budget).await;
                assert_eq!(**shown.borrow(), people([CAROL, DAVE]));
                assert!(recent.changes.is_empty(), "{user}, before: {before:?}");
                assert_eq!(recent.ask_at, None, "{user}, before: {before:?}");
            }
        }
        let requests = devices.server.requests();
        assert!(!requests.iter().any(|request| request.method == "PUT"));
    }

    /// The app's worker, where Bob was ignored and another device took that back at once: the sync
    /// has nothing to tell, and none of the questions got an answer.
    struct Unanswered {
        worker: crate::matrix::MatrixHandle,
        events: crate::matrix::MatrixEventRx,
        /// How often the server was asked who is ignored, and how often for news.
        asked: Arc<AtomicUsize>,
        syncs: Arc<AtomicUsize>,
        /// The sync fails.
        down: Arc<AtomicBool>,
        /// The server says who is ignored.
        says: Arc<AtomicBool>,
        root: std::path::PathBuf,
        _server: fake::Server,
    }

    impl Unanswered {
        async fn new(tag: &str) -> Self {
            use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};

            let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
            let (asked, syncs) = (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
            let (down, says) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
            let answer = {
                let (asked, syncs) = (asked.clone(), syncs.clone());
                let (down, says) = (down.clone(), says.clone());
                move |request: &fake::Request| {
                    if request.path.ends_with(LIST) {
                        if request.method != "GET" {
                            return None;
                        }
                        // The first is for the change.
                        let first = asked.fetch_add(1, Ordering::SeqCst) == 0;
                        let list = || Reply::Json(ignoring(&[]).to_string());
                        let says = first || says.load(Ordering::SeqCst);
                        return Some(if says { list() } else { no(500) });
                    }
                    if request.path.ends_with("/sync") {
                        syncs.fetch_add(1, Ordering::SeqCst);
                        if down.load(Ordering::SeqCst) {
                            return Some(no(500));
                        }
                    }
                    sync(request)
                }
            };
            let server = fake::Server::answering(json!({}), Box::new(answer)).await;
            let root = crate::matrix::test_folder(tag);
            let options = WorkerOptions {
                ignore_grace: Duration::from_millis(1),
                ..WorkerOptions::agent(SecretStoreMode::File)
            };
            let paths = crate::matrix::verify::tests::worker_paths(&root, "ignored");
            let (worker, events) = spawn_with(paths, options);
            worker.send(MatrixCmd::LoginPassword {
                homeserver: server.url.clone(),
                username: "alice".into(),
                password: String::from("pw").into(),
            });
            let mut this = Self {
                worker,
                events,
                asked,
                syncs,
                down,
                says,
                root,
                _server: server,
            };
            let caught_up = |event: &MatrixEvent| matches!(event, MatrixEvent::CaughtUp);
            this.until(caught_up, "caught up").await;
            let user_id = BOB.to_owned();
            this.worker.send(MatrixCmd::IgnoreUser {
                request: 1,
                user_id,
            });
            this.until(ignores(&[BOB]), "ignored").await;
            let tries = usize::try_from(TRIES).unwrap();
            rises_to(&this.asked, 1 + tries).await;
            this
        }

        async fn until(&mut self, wanted: impl Fn(&MatrixEvent) -> bool, what: &str) {
            let there = async {
                loop {
                    let event = self.events.recv().await.expect("worker stopped");
                    if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = &event {
                        panic!("{e}");
                    }
                    if wanted(&event) {
                        return;
                    }
                }
            };
            let there = tokio::time::timeout(Duration::from_secs(30), there).await;
            there.unwrap_or_else(|_| panic!("not {what}"));
        }

        async fn stop(mut self) {
            self.worker.send(MatrixCmd::Shutdown);
            while self.events.recv().await.is_some() {}
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn ignores(who: &'static [&'static str]) -> impl Fn(&MatrixEvent) -> bool {
        move |event| matches!(event, MatrixEvent::IgnoredUsers(now) if now == who)
    }

    async fn rises_to(count: &AtomicUsize, wanted: usize) {
        let there = async {
            while count.load(Ordering::SeqCst) < wanted {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let there = tokio::time::timeout(Duration::from_secs(20), there).await;
        there.unwrap_or_else(|_| panic!("not {wanted}"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn who_is_ignored_is_asked_for_when_the_sync_is_back() {
        let mut app = Unanswered::new("ignored-back").await;
        app.down.store(true, Ordering::SeqCst);
        let trouble = |event: &MatrixEvent| matches!(event, MatrixEvent::SyncTrouble(_));
        app.until(trouble, "in trouble").await;
        app.says.store(true, Ordering::SeqCst);
        app.down.store(false, Ordering::SeqCst);
        app.until(ignores(&[]), "asked for again").await;
        app.stop().await;
    }

    /// The browser says that it has no network, and answers of the sync go on coming. The first of
    /// them were on their way before; only after a while one says that there is a network after all.
    #[tokio::test(flavor = "multi_thread")]
    async fn answers_from_before_the_network_went_bring_no_question_who_is_ignored() {
        let app = Unanswered::new("ignored-network").await;
        let asked = app.asked.load(Ordering::SeqCst);
        app.worker.send(MatrixCmd::NetworkGone);
        rises_to(&app.asked, asked + 1).await;
        rises_to(&app.syncs, app.syncs.load(Ordering::SeqCst) + 20).await;
        assert_eq!(app.asked.load(Ordering::SeqCst), asked + 1);
        app.stop().await;
    }

    /// Sent all the same, it would be a list of one.
    #[tokio::test]
    async fn an_ignore_list_that_cannot_be_read_is_left_alone() {
        let mut answers = own_lists::testing::no_list();
        let odd = Reply::Json(r#"{"ignored_users":["@bob:localhost"]}"#.to_owned());
        answers.push((odd, "could not be read"));
        for (answer, why) in answers {
            let odd = json!({ "ignored_users": ["@bob:localhost"] });
            for synced in [None, Some(odd)] {
                let account = Account::new(LIST, json!({}), synced, answer.clone()).await;
                let told = after(&account, &[("@dave:localhost", true)]).await;
                let [Err(said)] = &*told else {
                    panic!("{why}: {told:?}");
                };
                assert!(said.contains(why), "{said}");
                assert_eq!(account.sent(), Vec::<serde_json::Value>::new(), "{why}");
            }
        }
    }

    /// The first answer of the server says who is ignored, and the tracker's task had no turn
    /// before that.
    #[test]
    fn a_change_of_the_ignore_list_before_the_trackers_first_turn_is_heard_of() {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };
        // The tracker's task is on a runtime of its own, which stands still at first.
        let (main, trackers) = (runtime(), runtime());
        let (tracker, _client, _server) = main.block_on(async {
            let syncs = std::sync::atomic::AtomicUsize::new(0);
            let server = fake::Server::answering(
                serde_json::json!({}),
                Box::new(move |request| {
                    let sync = request.path.ends_with("/sync");
                    if !sync || syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        return None;
                    }
                    let list = serde_json::json!({
                        "type": "m.ignored_user_list",
                        "content": { "ignored_users": { "@bob:localhost": {} } },
                    });
                    let answer = serde_json::json!({
                        "next_batch": "s2",
                        "account_data": { "events": [list] },
                    });
                    Some(fake::Reply::Json(answer.to_string()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let (events, _shown) = crate::matrix::matrix_event_channel();
            let start = IgnoreTracker::start(client.clone(), events, LOCAL_IGNORE_GRACE);
            let mut start = std::pin::pin!(start);
            let tracker = std::future::poll_fn(|cx| {
                let _there = trackers.enter();
                start.as_mut().poll(cx)
            })
            .await;
            client.sync_once(SyncSettings::default()).await.unwrap();
            (tracker, client, server)
        });
        let mut ignored = tracker.subscribe();
        let heard = trackers.block_on(async {
            let heard = ignored.wait_for(|ignored| !ignored.is_empty());
            tokio::time::timeout(Duration::from_secs(2), heard)
                .await
                .is_ok()
        });
        assert!(heard);
    }

    /// A search of the user directory the server never answers ends after its budget,
    /// with nothing found: the popup said "Searching…" until the user typed again.
    #[tokio::test]
    async fn a_user_search_the_server_never_answers_ends_after_its_budget() {
        let server = fake::Server::answering(
            serde_json::json!({ "join": {} }),
            Box::new(|request| {
                request
                    .path
                    .contains("/user_directory/")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let (events, mut shown) = crate::matrix::matrix_event_channel();
        let (_ignored, watched) = watch::channel(IgnoredSet::default());
        let mut searcher = UserSearcher::new(client, events, watched);
        searcher.budget = Duration::from_millis(300);
        searcher.start(7, "bob".to_owned());
        let answer = tokio::time::timeout(Duration::from_secs(5), shown.recv())
            .await
            .expect("the search waited on");
        let Some(MatrixEvent::UserSearchResults {
            generation: 7,
            results,
            more: false,
        }) = answer
        else {
            panic!("not answered");
        };
        assert!(results.is_empty());
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.path.contains("/user_directory/")),
            "the server was asked"
        );
    }

    /// The server says that it has more people than it was asked for, or gives just as many
    /// as were asked for: the answer says so, also when the ones given are all ignored.
    /// Before, nobody was told that the list is not all there is.
    #[tokio::test]
    async fn a_user_search_says_when_the_server_has_more_people() {
        for (given, limited, more) in [
            (0, false, false),
            (3, false, false),
            (3, true, true),
            (9, false, false),
            (10, false, true),
            (10, true, true),
        ] {
            let people: Vec<_> = (0..given)
                .map(|n| serde_json::json!({ "user_id": format!("@bob{n}:localhost") }))
                .collect();
            let found = serde_json::json!({ "results": people, "limited": limited }).to_string();
            let server = fake::Server::answering(
                serde_json::json!({ "join": {} }),
                Box::new(move |request| {
                    request
                        .path
                        .contains("/user_directory/")
                        .then(|| fake::Reply::Json(found.clone()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let everyone: HashSet<OwnedUserId> = (0..given)
                .map(|n| UserId::parse(format!("@bob{n}:localhost")).unwrap())
                .collect();
            for (ignored, left) in [(HashSet::new(), given), (everyone, 0)] {
                let (events, mut shown) = crate::matrix::matrix_event_channel();
                let (_ignored, watched) = watch::channel(Arc::new(ignored));
                let mut searcher = UserSearcher::new(client.clone(), events, watched);
                searcher.start(7, "bob".to_owned());
                let answer = tokio::time::timeout(Duration::from_secs(10), shown.recv())
                    .await
                    .expect("the search waited on");
                let Some(MatrixEvent::UserSearchResults {
                    generation: 7,
                    results,
                    more: said,
                }) = answer
                else {
                    panic!("not answered");
                };
                assert_eq!(results.len(), left, "{given} given, limited: {limited}");
                assert_eq!(said, more, "{given} given, limited: {limited}");
            }
        }
    }

    #[test]
    fn safe_mxc_validates_scheme_authority_media_and_control_chars() {
        fn uri(s: &str) -> &MxcUri {
            s.into()
        }
        assert_eq!(
            safe_mxc(uri("mxc://example.org/abc123")),
            Some("mxc://example.org/abc123".to_owned())
        );
        assert_eq!(safe_mxc(uri("mxc://example.org/")), None);
        assert_eq!(safe_mxc(uri("https://example.org/abc")), None);
        assert_eq!(safe_mxc(uri("mxc://../abc")), None);
        assert_eq!(safe_mxc(uri("mxc://example.org/abc\ndef")), None);
    }

    async fn login_worker(
        prefix: &str,
        homeserver: &str,
        username: &str,
        password: &str,
    ) -> (
        std::path::PathBuf,
        crate::matrix::MatrixHandle,
        crate::matrix::MatrixEventRx,
        String,
    ) {
        let nanos = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.to_owned(),
            username: username.to_owned(),
            password: password.to_owned().into(),
        });
        let user_id = loop {
            match tokio::time::timeout(Duration::from_secs(60), events.recv())
                .await
                .expect("timed out logging in")
                .expect("worker stopped")
            {
                MatrixEvent::LoggedIn { user_id } => break user_id,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        };
        (root, handle, events, user_id)
    }

    async fn wait_for_ignored(
        events: &mut crate::matrix::MatrixEventRx,
        target: &str,
        present: bool,
    ) {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::IgnoredUsers(list)
                        if list.iter().any(|u| u == target) == present =>
                    {
                        return;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for IgnoredUsers sync");
    }

    async fn wait_for_room_joined(events: &mut crate::matrix::MatrixEventRx, room_id: &str) {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                    {
                        return;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for room in Rooms list");
    }

    async fn wait_for_timeline_contains(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        needle: &str,
        present: bool,
    ) -> Option<String> {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } if rid == room_id => {
                        let found = messages.iter().find(|m| m.body.contains(needle)).map(|m| {
                            match &m.item {
                                Some(crate::model::ItemRef::Event(id)) => id.clone(),
                                _ => String::new(),
                            }
                        });
                        if found.is_some() == present {
                            return found;
                        }
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for timeline snapshot state")
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn ignore_syncs_across_clients_hides_and_restores_timeline_search_and_report() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .with_test_writer()
            .try_init();
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let (_root1, h1, mut ev1, _alice_id) =
            login_worker("matrix-rat-safety1", &homeserver, &username, &password).await;
        let (_root2, h2, mut ev2, _) =
            login_worker("matrix-rat-safety2", &homeserver, &username, &password).await;
        h2.send(MatrixCmd::Previews(true));

        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat safety test")
            .send()
            .await
            .unwrap();
        let bob_id = bob.user_id().unwrap().to_string();

        // Ensure clean baseline in case a previous run aborted mid-test.
        h1.send(MatrixCmd::UnignoreUser {
            request: 1,
            user_id: bob_id.clone(),
        });
        wait_for_ignored(&mut ev1, &bob_id, false).await;
        wait_for_ignored(&mut ev2, &bob_id, false).await;

        // Clear any leftover ignore state cleanly even if the test panics mid-run.
        let h1_guard = h1.clone();
        let bob_guard = bob_id.clone();
        let outcome = tokio::spawn(async move {
        // Create a public room (so continuwuity indexes members in `/user_directory/search`)
        // and invite bob.
        let tag = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        h1.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 42,
            name: format!("Safety Test {tag}"),
            topic: None,
            encrypted: false,
            alias: Some(format!("safety-test-{tag}")),
        }));
        let room_id = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Opened {
                        request: 42,
                        result,
                    }) => break result.expect("create room"),
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out creating room");

        wait_for_room_joined(&mut ev1, &room_id).await;
        wait_for_room_joined(&mut ev2, &room_id).await;

        h1.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        }));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Invited {
                        change: crate::matrix::Change::Invite,
                        result,
                        ..
                    }) => {
                        result.expect("invite bob");
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out inviting bob");

        let parsed_room = RoomId::parse(&room_id).unwrap();
        let bob_room = bob.join_room_by_id(&parsed_room).await.unwrap();

        // Second room never opened on h1: set up before ignoring bob so the invite/join
        // succeeds on homeservers with MSC4406 ignore rules; used later for `/context`
        // OpenEvent rejection, SuppressedNotice, and MarkRoomsRead.
        h1.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 43,
            name: format!("Safety Unread {tag}"),
            topic: None,
            encrypted: false,
            alias: None,
        }));
        let room2_id = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Opened {
                        request: 43,
                        result,
                    }) => break result.expect("create room2"),
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out creating room2");
        wait_for_room_joined(&mut ev1, &room2_id).await;
        h1.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room2_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        }));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Invited {
                        change: crate::matrix::Change::Invite,
                        result,
                        ..
                    }) => {
                        result.expect("invite bob to room2");
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out inviting bob to room2");
        let parsed_room2 = RoomId::parse(&room2_id).unwrap();
        let bob_room2 = bob.join_room_by_id(&parsed_room2).await.unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();

        // Verify UserDirectory search finds bob once both users share a room.
        h1.send(MatrixCmd::SearchUsers {
            generation: 1,
            query: "bob".into(),
        });
        let found_bob = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::UserSearchResults {
                        generation: 1,
                        results,
                        ..
                    } => break results.iter().any(|u| u.user_id == bob_id),
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for UserSearchResults");
        assert!(found_bob, "expected {bob_id} in directory search");

        h1.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        h2.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        let msg_text = format!("safety ping {}", std::process::id());
        bob_room
            .send(RoomMessageEventContent::text_plain(&msg_text))
            .await
            .unwrap();

        let event_id = wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, true)
            .await
            .expect("expected bob event id");
        wait_for_timeline_contains(&mut ev2, &room_id, &msg_text, true).await;

        // Report bob's message to the homeserver.
        h1.send(MatrixCmd::ReportContent {
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            reason: Some("safety integration test".into()),
        });
        let report_res = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::ReportResult(res) => break res,
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for ReportResult");
        report_res.expect("homeserver should accept content report");

        // Ignoring bob on client 1 syncs to client 2, hides bob's message on both
        // timelines, hides bob from room previews, and omits bob from user search.
        h1.send(MatrixCmd::IgnoreUser {
            request: 1,
            user_id: bob_id.clone(),
        });
        wait_for_ignored(&mut ev1, &bob_id, true).await;
        wait_for_ignored(&mut ev2, &bob_id, true).await;
        wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, false).await;
        wait_for_timeline_contains(&mut ev2, &room_id, &msg_text, false).await;

        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev2.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().find(|r| r.id == room_id).is_some_and(|r| {
                            !r.preview.as_deref().is_some_and(|p| p.contains(&msg_text))
                        }) =>
                    {
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for preview suppression");

        h1.send(MatrixCmd::SearchUsers {
            generation: 2,
            query: "bob".into(),
        });
        let still_shown = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::UserSearchResults {
                        generation: 2,
                        results,
                        ..
                    } => break results.iter().any(|u| u.user_id == bob_id),
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for filtered UserSearchResults");
        assert!(
            !still_shown,
            "ignored user should be omitted from directory search"
        );

        // Jumping to an ignored user's message rejects cleanly via JumpFailed (warm cache).
        h1.send(MatrixCmd::OpenEvent {
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            thread_root: None,
            generation: 99,
        });
        let jump_reason = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::JumpFailed {
                        generation: 99,
                        reason,
                    } => break reason,
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for warm-cache JumpFailed");
        assert!(jump_reason.contains("ignored"), "{jump_reason}");

        // Ignored bob speaks in unopened room2: Continuwuity's MSC4406 may withhold the
        // event or notification from sync altogether, or emit `SuppressedNotice` — in
        // either case no `MatrixEvent::Notice` may be emitted for room2.
        let bob_sent = bob_room2
            .send(RoomMessageEventContent::text_plain("unread while ignored"))
            .await
            .unwrap();
        let bob_ev2 = bob_sent.response.event_id.to_string();

        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = ev1.recv().await {
                match ev {
                    MatrixEvent::Notice(n) if n.room_id == room2_id => {
                        panic!("must not emit Notice for ignored sender: {n:?}");
                    }
                    MatrixEvent::SuppressedNotice { room_id: rid } if rid == room2_id => {
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await;

        // `/context` OpenEvent on unopened room2 rejects with "ignored" without opening.
        h1.send(MatrixCmd::OpenEvent {
            room_id: room2_id.clone(),
            event_id: bob_ev2,
            thread_root: None,
            generation: 100,
        });
        let ctx_reason = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Notice(n) if n.room_id == room2_id => {
                        panic!("must not emit Notice for ignored sender: {n:?}");
                    }
                    MatrixEvent::JumpFailed {
                        generation: 100,
                        reason,
                    } => break reason,
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for /context JumpFailed");
        assert!(ctx_reason.contains("ignored"), "{ctx_reason}");

        // Mark room2 unread then run MarkRoomsRead: exercises fallback read marking even
        // when room2 holds no visible non-ignored messages in its timeline.
        h1.send(MatrixCmd::SetUnread {
            room_id: room2_id.clone(),
            unread: true,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(list)
                        if list
                            .iter()
                            .find(|r| r.id == room2_id)
                            .is_some_and(|r| r.marked_unread) =>
                    {
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for room2 marked_unread");
        h1.send(MatrixCmd::MarkRoomsRead {
            room_ids: vec![room2_id.clone()],
            public: false,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(err) => panic!("MarkRoomsRead failed: {err}"),
                    MatrixEvent::Rooms(list)
                        if list
                            .iter()
                            .find(|r| r.id == room2_id)
                            .is_some_and(|r| !r.marked_unread && !r.unread && r.notifications == 0) =>
                    {
                        break;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for room2 unread count to clear");

        let _ = bob_room2.leave().await;
        h1.send(MatrixCmd::Manage(ManageCmd::Leave {
            room_id: room2_id.clone(),
        }));
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = ev1.recv().await {
                if matches!(ev, MatrixEvent::Manage(ManageEvent::Left { room_id: rid, .. }) if rid == room2_id) {
                    break;
                }
            }
        })
        .await;

        // Unignoring bob syncs and restores bob's message in the live timeline.
        h1.send(MatrixCmd::UnignoreUser {
            request: 1,
            user_id: bob_id.clone(),
        });
        wait_for_ignored(&mut ev1, &bob_id, false).await;
        wait_for_ignored(&mut ev2, &bob_id, false).await;
        wait_for_timeline_contains(&mut ev1, &room_id, &msg_text, true).await;

        // Clean up test room and workers so alice's account remains clean.
        let _ = bob_room.leave().await;
        let _ = bob.matrix_auth().logout().await;
        h1.send(MatrixCmd::Manage(ManageCmd::Leave {
            room_id: room_id.clone(),
        }));
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = ev1.recv().await {
                if matches!(ev, MatrixEvent::Manage(ManageEvent::Left { room_id: rid, .. }) if rid == room_id) {
                    break;
                }
            }
        })
        .await;
        h1.send(MatrixCmd::Shutdown);
        h2.send(MatrixCmd::Shutdown);
        drop(h1);
        drop(h2);
        tokio::time::timeout(Duration::from_secs(15), async {
            while ev1.recv().await.is_some() {}
        })
        .await
        .expect("timed out shutting down worker 1");
        tokio::time::timeout(Duration::from_secs(15), async {
            while ev2.recv().await.is_some() {}
        })
        .await
        .expect("timed out shutting down worker 2");
        let _ = std::fs::remove_dir_all(_root1);
        let _ = std::fs::remove_dir_all(_root2);
        })
        .await;
        if let Err(err) = outcome {
            h1_guard.send(MatrixCmd::UnignoreUser {
                request: 1,
                user_id: bob_guard,
            });
            tokio::time::sleep(Duration::from_secs(1)).await;
            h1_guard.send(MatrixCmd::Shutdown);
            std::panic::resume_unwind(err.into_panic());
        }
    }

    /// A client beside the worker's, without a sync.
    async fn client_of(homeserver: &str, username: &str, password: &str) -> Client {
        let client = Client::builder().homeserver_url(homeserver).build();
        let client = client.await.unwrap();
        client
            .matrix_auth()
            .login_username(username, password)
            .initial_device_display_name("matrix-rat safety test")
            .send()
            .await
            .unwrap();
        client
    }

    /// Alice's lists as the server has them: who is ignored, and the direct chats.
    async fn lists_of(alice: &Client) -> [serde_json::Value; 2] {
        let mut lists = [json!({}), json!({})];
        for (list, kind) in lists.iter_mut().zip(LISTS) {
            let there = alice.account().fetch_account_data(kind).await.unwrap();
            if let Some(there) = there {
                *list = serde_json::from_str(there.json().get()).unwrap();
            }
        }
        lists
    }

    async fn put_lists(alice: &Client, lists: &[serde_json::Value; 2]) {
        for (list, kind) in lists.iter().zip(LISTS) {
            let list = matrix_sdk::ruma::serde::Raw::new(list).unwrap();
            let list = list.cast_unchecked();
            alice
                .account()
                .set_account_data_raw(kind, list)
                .await
                .unwrap();
        }
    }

    const LISTS: [GlobalAccountDataEventType; 2] = [
        GlobalAccountDataEventType::IgnoredUserList,
        GlobalAccountDataEventType::Direct,
    ];

    /// Alice ignores somebody here and marks a chat, while the sync gets no answer: from the
    /// login on, or only later. What another device of hers has put on the lists, of which
    /// nothing has come here, stays on them.
    async fn lists_keep_what_another_device_added(folder: &str, from_the_login: bool) {
        use matrix_sdk::ruma::api::client::membership::{invite_user, leave_room};

        use crate::matrix::Change;
        use crate::matrix::chaos::{Fault, Proxy, Rule};

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let other = client_of(&homeserver, &username, &password).await;
        let before = lists_of(&other).await;
        let server = other.user_id().unwrap().server_name().to_owned();
        let user = |name: &str| format!("@{name}-{}:{server}", std::process::id());
        let (there, here, bob) = (user("there"), user("here"), format!("@bob:{server}"));
        let add = async || {
            let [mut ignored, mut direct] = before.clone();
            ignored["ignored_users"][&there] = json!({});
            direct[&there] = json!(["!there:localhost"]);
            put_lists(&other, &[ignored, direct]).await;
        };

        let proxy = Proxy::start(&homeserver).await;
        proxy.short_polls(Duration::from_secs(1));
        if from_the_login {
            proxy.add(Rule::on("/sync", Fault::Stall { after_head: false }).method("POST"));
            add().await;
        }
        let (root, handle, mut events, _) =
            login_worker(folder, &proxy.url, &username, &password).await;
        if !from_the_login {
            proxy.hold_sync().await;
            add().await;
        }

        handle.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 1,
            name: "Safety chat".to_owned(),
            topic: None,
            encrypted: false,
            alias: None,
        }));
        let room_id = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let event = events.recv().await.expect("worker stopped");
                if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) = event {
                    break result.expect("create room");
                }
            }
        })
        .await
        .expect("timed out creating the room");
        let room = RoomId::parse(&room_id).unwrap();
        let bobs = invite_user::v3::InviteUserId::new(bob.as_str().try_into().unwrap());
        other
            .send(invite_user::v3::Request::new(room.clone(), bobs.into()))
            .await
            .unwrap();

        handle.send(MatrixCmd::IgnoreUser {
            request: 1,
            user_id: here.clone(),
        });
        handle.send(MatrixCmd::Manage(ManageCmd::SetDirect {
            room_id: room_id.clone(),
            direct: true,
        }));
        let mut told = Vec::new();
        let answers = tokio::time::timeout(Duration::from_secs(60), async {
            while told.len() < 2 {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::IgnoreResult { result, .. }
                    | MatrixEvent::Manage(ManageEvent::Done {
                        change: Change::Direct(true),
                        result,
                        ..
                    }) => told.push(result),
                    _ => {}
                }
            }
        })
        .await;

        // As it was, before anything can fail.
        let [ignored, direct] = lists_of(&other).await;
        put_lists(&other, &before).await;
        let _ = other.send(leave_room::v3::Request::new(room)).await;
        handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(15), async {
            while events.recv().await.is_some() {}
        })
        .await;
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);

        answers.expect("timed out waiting for the answers");
        assert_eq!(told, [Ok(()), Ok(())]);
        let ignored = ignored["ignored_users"].as_object().unwrap();
        let chats = |user: &str| direct[user].as_array().cloned().unwrap_or_default();
        assert_eq!(
            (ignored.contains_key(&here), ignored.contains_key(&there)),
            (true, true),
            "ignored here and there, chats there: {}",
            chats(&there).len()
        );
        assert_eq!(chats(&there), [json!("!there:localhost")]);
        assert!(chats(&bob).contains(&json!(room_id)), "marked here");
    }

    /// Bob invites Alice to a direct chat, and with the sync hanging she accepts, and then leaves
    /// another one. Both times another device of hers has just put a chat on the list. The SDK
    /// makes both changes, in the list that the store has.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_direct_chats_accepted_and_left_while_the_sync_hangs_keep_the_others() {
        use matrix_sdk::ruma::api::client::membership::{forget_room, leave_room};
        use matrix_sdk::ruma::api::client::room::create_room;

        use crate::matrix::RoomSummary;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let other = client_of(&homeserver, &username, &password).await;
        let bob = client_of(&homeserver, "bob", "bobpass").await;
        let alice_id = other.user_id().unwrap().to_owned();
        let bob_id = bob.user_id().unwrap().to_string();
        let before = lists_of(&other).await;

        // One that Alice is in and that is on her list, and one that she is invited to.
        let mut request = create_room::v3::Request::new();
        request.name = Some("Safety old chat".to_owned());
        let old = other.send(request).await.unwrap().room_id;
        let [ignored, mut direct] = before.clone();
        let mut add = |user: &str, room: &str| {
            let chats = direct[user].as_array().cloned().unwrap_or_default();
            direct[user] = chats.into_iter().chain([json!(room)]).collect();
            direct.clone()
        };
        let list = add(&bob_id, old.as_str());
        put_lists(&other, &[ignored.clone(), list]).await;
        let mut request = create_room::v3::Request::new();
        request.is_direct = true;
        request.invite = vec![alice_id];
        let new = bob.send(request).await.unwrap().room_id;

        let proxy = crate::matrix::chaos::Proxy::start(&homeserver).await;
        proxy.short_polls(Duration::from_secs(1));
        let (root, handle, mut events, _) =
            login_worker("safety-chats", &proxy.url, &username, &password).await;
        let known = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let MatrixEvent::Rooms(rooms) = events.recv().await.expect("worker stopped") {
                    let on_the_list = |r: &RoomSummary| r.id == old.as_str() && r.direct;
                    let invited = |r: &RoomSummary| r.id == new.as_str() && r.is_pending();
                    if rooms.iter().any(on_the_list) && rooms.iter().any(invited) {
                        return;
                    }
                }
            }
        })
        .await;
        proxy.hold_sync().await;

        let there = format!("@there-{}:localhost", std::process::id());
        let list = add(&there, "!first:localhost");
        put_lists(&other, &[ignored.clone(), list.clone()]).await;
        handle.send(MatrixCmd::Join {
            room_id: new.to_string(),
        });
        // Nothing tells of it but the list itself.
        let accepted = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let [_, now] = lists_of(&other).await;
                if now != list {
                    return now;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;

        // The next one, on what is to be there by now.
        let list = add(&there, "!second:localhost");
        let mut list = [ignored, list];
        let bobs = list[1][&bob_id].as_array_mut().unwrap();
        bobs.push(json!(new));
        put_lists(&other, &list).await;
        handle.send(MatrixCmd::Manage(ManageCmd::Leave {
            room_id: old.to_string(),
        }));
        let left = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let event = events.recv().await.expect("worker stopped");
                if let MatrixEvent::Manage(ManageEvent::Left { result, .. }) = event {
                    return result;
                }
            }
        })
        .await;
        let [_, last] = lists_of(&other).await;

        // As it was, before anything can fail.
        put_lists(&other, &before).await;
        for (client, room) in [(&other, &old), (&other, &new), (&bob, &new)] {
            let _ = client
                .send(leave_room::v3::Request::new(room.clone()))
                .await;
            let _ = client
                .send(forget_room::v3::Request::new(room.clone()))
                .await;
        }
        handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(15), async {
            while events.recv().await.is_some() {}
        })
        .await;
        for client in [&other, &bob] {
            let _ = client.matrix_auth().logout().await;
        }
        let _ = std::fs::remove_dir_all(root);

        known.expect("both rooms are known here");
        left.expect("the room was left").unwrap();
        let has = |list: &serde_json::Value, user: &str, room: &str| {
            let chats = list[user].as_array();
            chats.is_some_and(|chats| chats.contains(&json!(room)))
        };
        let accepted = accepted.expect("the list changed after the invitation was accepted");
        let of_both = [&accepted, &last].map(|list| {
            let there = has(list, &there, "!first:localhost");
            [
                there,
                has(list, &bob_id, new.as_str()),
                has(list, &bob_id, old.as_str()),
            ]
        });
        assert_eq!(
            (of_both, has(&last, &there, "!second:localhost")),
            ([[true, true, true], [true, true, false]], true),
            "chats of the other device, the one accepted, and the one left"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_lists_changed_before_the_first_sync_answer_lose_nothing() {
        lists_keep_what_another_device_added("safety-first", true).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_lists_changed_while_the_sync_hangs_lose_nothing() {
        lists_keep_what_another_device_added("safety-behind", false).await;
    }

    /// A panic inside user directory search emits an empty `UserSearchResults`
    /// reply so the UI search spinner clears instead of hanging.
    #[tokio::test]
    async fn panicking_user_search_emits_empty_results_fallback() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_user_search(9, tx, async {
            panic!("synthetic user search panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::UserSearchResults {
                generation: 9,
                ref results,
                more: false,
            }) if results.is_empty()
        ));
    }
}
