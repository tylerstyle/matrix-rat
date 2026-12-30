use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::OwnedUserId;
use matrix_sdk::ruma::events::GlobalAccountDataEventType;
use serde_json::json;
use tokio::sync::watch;

use super::{
    IgnoreOp, IgnoreTracker, IgnoredSet, LOCAL_IGNORE_GRACE, Recent, TRIES, carry_out,
    handle_ignore_op, ignore_list_changes, sorted_ids,
};
use crate::matrix::own_lists::testing::Account;
use crate::matrix::own_lists::{self, List, NotChanged};
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::time::Instant;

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

/// The window waits for the answer to its request, and the queue goes on.
#[tokio::test]
async fn a_change_of_the_ignore_list_that_panics_is_answered_as_a_failure() {
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let (shown, _) = watch::channel(IgnoredSet::default());
    let mut recent = Recent::new(LOCAL_IGNORE_GRACE);
    let change = async { panic!("a secret name") };
    let bob = OwnedUserId::try_from(BOB).unwrap();
    let limit = Duration::from_secs(20);
    let result = carry_out(change, &events, &shown, &mut recent, (bob, true), limit);
    let why = "something went wrong on this device";
    assert_eq!(result.await, Err(why.to_owned()));
    assert!(shown.borrow().is_empty());
    assert!(told.try_recv().is_err(), "the list is as it was");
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
