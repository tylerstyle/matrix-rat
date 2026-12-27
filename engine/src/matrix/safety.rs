//! People & safety helpers: ignored users, content reporting, and user directory search.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::ignored_user_list::{IgnoredUser, IgnoredUserListEventContent};
use matrix_sdk::ruma::{EventId, MxcUri, OwnedUserId, RoomId, UserId};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use super::{MatrixEvent, UserMatch};
use crate::rt::{self, JoinHandle};
use crate::text::{is_blank, sanitize_line};
use crate::time::Instant;

pub(super) type IgnoredSet = Arc<HashSet<OwnedUserId>>;

const USER_SEARCH_LIMIT: u64 = 10;
const LOCAL_IGNORE_GRACE: Duration = Duration::from_secs(10);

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

enum IgnoreOp {
    Set {
        request: u64,
        user_id: String,
        ignore: bool,
    },
}

/// Keeps the session's `m.ignored_user_list` cached for all worker subsystems and
/// serializes local ignore/unignore writes so rapid edits do not clobber one another
/// before `/sync` reflects them back.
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
    pub(super) async fn start(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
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
            let mut local_content: Option<(Instant, IgnoredUserListEventContent)> = None;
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
                                    &mut local_content,
                                    op,
                                    super::requests::STEP,
                                )
                                .await;
                            }
                            sync_list = futures::StreamExt::next(&mut stream) => {
                                let Some(ids) = sync_list else { break };
                                let synced: HashSet<OwnedUserId> = ids.into_iter().collect();
                                if let Some((at, ref pending)) = local_content {
                                    let pending_set: HashSet<OwnedUserId> =
                                        pending.ignored_users.keys().cloned().collect();
                                    if synced != pending_set && at.elapsed() < LOCAL_IGNORE_GRACE {
                                        // An in-flight `/sync` from before our PUT: wait for the echo.
                                        continue;
                                    }
                                    local_content = None;
                                }
                                if **tx.borrow() != synced {
                                    let ids = sorted_ids(&synced);
                                    let _ = tx.send(Arc::new(synced));
                                    let _ = events.send(MatrixEvent::IgnoredUsers(ids));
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

    pub(super) fn stop(self) {
        drop(self);
    }
}

impl Drop for IgnoreTracker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One change of the ignore list; `budget` bounds its request.
async fn handle_ignore_op(
    client: &Client,
    events: &crate::matrix::MatrixEventTx,
    tx: &watch::Sender<IgnoredSet>,
    local_content: &mut Option<(Instant, IgnoredUserListEventContent)>,
    op: IgnoreOp,
    budget: Duration,
) {
    let IgnoreOp::Set {
        request,
        user_id,
        ignore,
    } = op;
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

    let mut content = if let Some((_, pending)) = local_content.as_ref() {
        pending.clone()
    } else {
        match read_ignored_content(client).await {
            Ok(existing) => existing,
            Err(err) => {
                let _ = events.send(MatrixEvent::IgnoreResult {
                    request,
                    user_id,
                    ignored: ignore,
                    result: Err(format!("{err:#}")),
                });
                return;
            }
        }
    };

    if ignore {
        content
            .ignored_users
            .insert(parsed.clone(), IgnoredUser::new());
    } else {
        content.ignored_users.remove(&parsed);
    }

    // In a queue: a server that asks for minutes of patience holds up the changes behind
    // this one no longer than the budget.
    let sent = rt::timeout(budget, client.account().set_account_data(content.clone()))
        .await
        .map_or_else(
            |_| Err(super::requests::TOO_SLOW.to_owned()),
            |sent| sent.map_err(|err| format!("{err:#}")),
        );
    match sent {
        Ok(_) => {
            let next: HashSet<OwnedUserId> = content.ignored_users.keys().cloned().collect();
            let ids = sorted_ids(&next);
            *local_content = Some((Instant::now(), content));
            let _ = tx.send(Arc::new(next));
            let _ = events.send(MatrixEvent::IgnoredUsers(ids));
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: ignore,
                result: Ok(()),
            });
        }
        Err(why) => {
            let _ = events.send(MatrixEvent::IgnoreResult {
                request,
                user_id,
                ignored: ignore,
                result: Err(why),
            });
        }
    }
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
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{MxcUri, RoomId};

    use super::*;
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
        use crate::matrix::spaces::fake;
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
        let mut local = None;
        let op = IgnoreOp::Set {
            request: 7,
            user_id: "@bob:localhost".to_owned(),
            ignore: true,
        };
        let short = Duration::from_millis(300);
        let ignored = tokio::time::timeout(
            Duration::from_secs(5),
            handle_ignore_op(&client, &events, &tx, &mut local, op, short),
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

    /// The first answer of the server says who is ignored, and the tracker's task had no turn
    /// before that.
    #[test]
    fn a_change_of_the_ignore_list_before_the_trackers_first_turn_is_heard_of() {
        use crate::matrix::spaces::fake;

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
            let mut start = std::pin::pin!(IgnoreTracker::start(client.clone(), events));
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
        use crate::matrix::spaces::fake;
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
        use crate::matrix::spaces::fake;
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
                request: 2,
                user_id: bob_guard,
            });
            tokio::time::sleep(Duration::from_secs(1)).await;
            h1_guard.send(MatrixCmd::Shutdown);
            std::panic::resume_unwind(err.into_panic());
        }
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
