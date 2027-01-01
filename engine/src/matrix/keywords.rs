//! Notification keywords: words that make a message notify like a mention. They are
//! push rules of kind `content` in the account data on the server, so the account's
//! other clients use them too; nothing of them is kept here.
//!
//! The worker owns the SDK's notification settings. The UI sees the list while its
//! popup is open, and the outcome of what it asked for. Keywords say what the user
//! cares about: they stay out of logs and `Debug` output.

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::notification_settings::NotificationSettings;
use matrix_sdk::ruma::api::client::push::set_pushrule_actions;
use matrix_sdk::ruma::push::{Action, HighlightTweakValue, RuleKind, SoundTweakValue, Tweak};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use super::MatrixEvent;
use super::answer::{self, Listener as _, Missed, caught_within};
use super::reach::Reach;
use super::reason::{explain, of_push_rules};
use crate::logsafe::{self, Why};
use crate::rt::{self, JoinHandle, JoinSet};

/// The most keywords sent to the popup; the rest are only counted.
pub const MAX_KEYWORDS: usize = 100;

// ----- what the UI sees ---------------------------------------------------------------

pub enum KeywordsCmd {
    /// The popup opened (with a number, which the lists for it quote) or closed. While
    /// it is open, [`KeywordsEvent::List`] is sent at once and on every change of the
    /// push rules, made here or in another client.
    Watch(Option<u64>),
    Add {
        request: u64,
        keyword: String,
    },
    Remove {
        request: u64,
        keyword: String,
    },
}

/// Never prints a keyword.
impl std::fmt::Debug for KeywordsCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Watch(watch) => write!(f, "Watch({watch:?})"),
            Self::Add { request, .. } => write!(f, "Add(request {request})"),
            Self::Remove { request, .. } => write!(f, "Remove(request {request})"),
        }
    }
}

pub enum KeywordsEvent {
    /// The keywords as the account has them now, sorted, at most [`MAX_KEYWORDS`] of
    /// them; `total` counts them all.
    List {
        /// The [`KeywordsCmd::Watch`] this is news for.
        watch: u64,
        keywords: Vec<String>,
        total: usize,
    },
    /// The outcome of an [`KeywordsCmd::Add`] or [`KeywordsCmd::Remove`]; the error is
    /// for the user.
    Done {
        request: u64,
        result: Result<(), String>,
    },
    /// The watcher stopped unexpectedly.
    WatchEnded { watch: u64, reason: String },
}

/// Never prints a keyword, nor the reason of a failure.
impl std::fmt::Debug for KeywordsEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::List {
                watch,
                keywords,
                total,
            } => write!(f, "List(watch {watch}, {} of {total})", keywords.len()),
            Self::Done { request, result } => {
                write!(f, "Done(request {request}, ok: {})", result.is_ok())
            }
            Self::WatchEnded { watch, .. } => write!(f, "WatchEnded(watch {watch})"),
        }
    }
}

/// Sorts the keywords as the popup lists them and keeps the first [`MAX_KEYWORDS`];
/// also says how many there were. The demo uses it for its own list.
pub fn shown_keywords(mut keywords: Vec<String>) -> (Vec<String>, usize) {
    let total = keywords.len();
    keywords.sort_by_cached_key(|keyword| (keyword.to_lowercase(), keyword.clone()));
    keywords.truncate(MAX_KEYWORDS);
    (keywords, total)
}

// ----- the worker side ----------------------------------------------------------------

/// Lives as long as a session.
/// How long a change may take, and as long again what follows it where a keyword is added. The
/// browser's SDK bounds neither.
const BUDGET: Duration = super::requests::STEP.saturating_mul(2);

pub struct Keywords {
    client: Client,
    /// The session's one instance: changes made through it show in it at once, and
    /// it hears of the changes other clients make.
    settings: NotificationSettings,
    events: crate::matrix::MatrixEventTx,
    /// Whether anybody is there, where the SDK does not say why a change failed.
    reach: Reach,
    watcher: Option<JoinHandle<()>>,
    /// Asks the watcher to look again: a change made here is not announced by the
    /// settings until the server sends it back.
    refresh: Arc<Notify>,
    tasks: JoinSet<()>,
}

impl Keywords {
    pub fn new(
        client: Client,
        settings: NotificationSettings,
        events: crate::matrix::MatrixEventTx,
        reach: Reach,
    ) -> Self {
        Self {
            client,
            settings,
            events,
            reach,
            watcher: None,
            refresh: Arc::new(Notify::new()),
            tasks: JoinSet::new(),
        }
    }

    /// Every request runs in a task of its own: none may hold up the session.
    pub fn handle(&mut self, command: KeywordsCmd) {
        while self.tasks.try_join_next().is_some() {}
        tracing::debug!(?command, "notification keywords");
        match command {
            KeywordsCmd::Watch(watch_id) => {
                if let Some(old) = self.watcher.take() {
                    old.abort();
                }
                if let Some(id) = watch_id {
                    let settings = self.settings.clone();
                    let events = self.events.clone();
                    let refresh = self.refresh.clone();
                    let ended = KeywordsEvent::WatchEnded {
                        watch: id,
                        reason: "Keyword updates stopped unexpectedly.".to_owned(),
                    };
                    self.watcher = Some(rt::spawn(answer::watch(
                        "keywords::watch",
                        events.clone(),
                        MatrixEvent::Keywords(ended),
                        watch(settings, events, refresh, id),
                    )));
                }
            }
            KeywordsCmd::Add { request, keyword } => {
                self.tasks.spawn(change(
                    self.events.clone(),
                    self.refresh.clone(),
                    request,
                    BUDGET,
                    add(self.settings.clone(), keyword.clone(), self.reach.clone()),
                    mark_as_mention(self.client.clone(), keyword),
                ));
            }
            KeywordsCmd::Remove { request, keyword } => {
                self.tasks.spawn(change(
                    self.events.clone(),
                    self.refresh.clone(),
                    request,
                    BUDGET,
                    remove(self.settings.clone(), keyword, self.reach.clone()),
                    std::future::ready(Ok(())),
                ));
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.tasks.abort_all();
    }
}

impl Drop for Keywords {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sends the keywords now and whenever they may have changed, until it is aborted.
/// One task does all the sending, so that an older list never arrives after a newer.
async fn watch(
    settings: NotificationSettings,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    id: u64,
) {
    let mut changes = settings.subscribe_to_changes();
    let mut open = true;
    let mut last = None;
    loop {
        let now = shown_keywords(settings.enabled_keywords().await.into_iter().collect());
        if last.as_ref() != Some(&now) {
            let (keywords, total) = now.clone();
            let event = KeywordsEvent::List {
                watch: id,
                keywords,
                total,
            };
            if events.send(MatrixEvent::Keywords(event)).is_err() {
                return;
            }
            last = Some(now);
        }
        tokio::select! {
            change = changes.recv(), if open => {
                // Missed news means something changed: look again all the same.
                if matches!(change, Err(RecvError::Closed)) {
                    open = false;
                }
            }
            () = refresh.notified() => {}
        }
    }
}

/// Does `work`, and `marking` once that is done, and tells what came of it, also if one of them
/// panics or takes longer than `budget`, as the popup waits for it; the open popup is then sent the
/// list as it is now.
async fn change(
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    request: u64,
    budget: Duration,
    work: impl Future<Output = Result<(), String>>,
    marking: impl Future<Output = Result<(), String>>,
) {
    let missed = |missed| {
        Err(match missed {
            Missed::Panicked => "Could not update the keyword.".to_owned(),
            Missed::Late => super::requests::late("update the keyword"),
        })
    };
    let result = match caught_within("keywords::request", budget, missed, work).await {
        // By a limit of its own: the keyword is there, whatever becomes of its mark.
        Ok(()) => {
            let missed = |_| Err(MAYBE_MARKED.to_owned());
            caught_within("keywords::mark_as_mention", budget, missed, marking).await
        }
        Err(why) => Err(why),
    };
    events.tell(MatrixEvent::Keywords(KeywordsEvent::Done {
        request,
        result,
    }));
    // Also after a failure: a keyword can be added and then fail to be marked as a mention, and
    // the list must show it for it to be removed.
    refresh.notify_one();
}

async fn add(settings: NotificationSettings, keyword: String, reach: Reach) -> Result<(), String> {
    settings.add_keyword(keyword).await.map_err(|err| {
        tracing::warn!("a notification keyword could not be added");
        format!("Could not add the keyword: {}", of_push_rules(&err, &reach))
    })
}

/// The keyword is there, and only notifies, because of `why`: that comes last, as the server's own
/// words in it can be long. Short, so that it is whole in the window on a phone.
fn not_marked(why: &str) -> String {
    format!("Added, but not as a mention (remove and add it again): {why}")
}

/// The same where it is not known whether the server took that part.
const MAYBE_MARKED: &str = "Added. It is not known whether as a mention: if it only notifies, \
                            remove it and add it again.";

/// The SDK makes a keyword's rule notify (with a sound) but not highlight. Other
/// clients (Element on the web, for one) highlight it too, and so the user's choice
/// reaches everything that follows the push rules: the "mention" of a notification,
/// the mention badge of a room.
async fn mark_as_mention(client: Client, keyword: String) -> Result<(), String> {
    let actions = vec![
        Action::Notify,
        Action::SetTweak(Tweak::Sound(SoundTweakValue::Default)),
        Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes)),
    ];
    let request = set_pushrule_actions::v3::Request::new(RuleKind::Content, keyword, actions);
    client.send(request).await.map(|_| ()).map_err(|err| {
        let why = logsafe::kind(&err);
        tracing::warn!(%why, "a notification keyword could not be marked as a mention");
        unmarked(why, &explain(&err))
    })
}

/// What is said of a mark that failed for `why`, which reads `told` to the user. That the keyword is
/// no mention is said only where the server refused it, or was never asked. An answer that came too
/// late, or not whole, may have been a yes; so may one that broke off, which is all that the browser
/// tells of any failed request. And what stands before the server can say that it has a problem after
/// the server did it.
fn unmarked(why: Why, told: &str) -> String {
    let too_many = matches!(why, Why::Http { status: 429, .. });
    let never_asked = matches!(why, logsafe::NO_CONNECTION | logsafe::PLAIN_HTTP);
    if why.is_refusal() || too_many || never_asked {
        not_marked(told)
    } else {
        MAYBE_MARKED.to_owned()
    }
}

async fn remove(
    settings: NotificationSettings,
    keyword: String,
    reach: Reach,
) -> Result<(), String> {
    settings.remove_keyword(&keyword).await.map_err(|err| {
        tracing::warn!("a notification keyword could not be removed");
        format!(
            "Could not remove the keyword: {}",
            of_push_rules(&err, &reach)
        )
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::matrix::{MatrixCmd, spawn};
    use crate::paths::Paths;

    #[test]
    fn keywords_are_listed_in_order_and_cut_at_the_limit() {
        let (shown, total) = shown_keywords(vec!["lunch".into(), "Deploy".into(), "alpha".into()]);
        assert_eq!(shown, ["alpha", "Deploy", "lunch"]);
        assert_eq!(total, 3);
        let many: Vec<String> = (0..MAX_KEYWORDS + 30).map(|n| format!("k{n:03}")).collect();
        let (shown, total) = shown_keywords(many);
        assert_eq!(shown.len(), MAX_KEYWORDS);
        assert_eq!(total, MAX_KEYWORDS + 30);
        assert_eq!(shown[0], "k000");
    }

    #[test]
    fn debug_output_names_no_keyword_and_no_reason() {
        let printed = format!(
            "{:?} {:?} {:?} {:?} {:?}",
            KeywordsCmd::Add {
                request: 1,
                keyword: "secret-project".into(),
            },
            KeywordsCmd::Remove {
                request: 2,
                keyword: "secret-project".into(),
            },
            KeywordsCmd::Watch(Some(3)),
            KeywordsEvent::List {
                watch: 3,
                keywords: vec!["secret-project".into()],
                total: 1,
            },
            KeywordsEvent::Done {
                request: 2,
                result: Err("Could not remove secret-project".into()),
            },
        );
        assert!(!printed.contains("secret"), "{printed}");
        assert!(printed.contains("request 1") && printed.contains("watch 3"));
        let command = MatrixCmd::Keywords(KeywordsCmd::Add {
            request: 4,
            keyword: "secret-project".into(),
        });
        let event = MatrixEvent::Keywords(KeywordsEvent::List {
            watch: 3,
            keywords: vec!["secret-project".into()],
            total: 1,
        });
        assert!(!format!("{command:?} {event:?}").contains("secret"));
    }

    /// Adds a keyword, sees it listed, removes it and sees it gone, against a local
    /// homeserver (see `a_poll_is_started_voted_in_and_ended_and_a_sticker_arrives`).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_keyword_is_added_listed_removed_and_gone() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let root = std::env::temp_dir().join(format!("matrix-rat-keywords-{}", std::process::id()));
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
            homeserver,
            username,
            password: password.into(),
        });

        let keyword = format!("ratword{}", std::process::id());
        let wait = async {
            // 0: waiting for the session, 1: added and waiting to see it, 2: seen and
            // removed, waiting to see it gone.
            let mut step = 0;
            loop {
                let event = events.recv().await.expect("worker stopped");
                assert!(!format!("{event:?}").contains(&keyword));
                match event {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(_) if step == 0 => {
                        step = 1;
                        handle.send(MatrixCmd::Keywords(KeywordsCmd::Watch(Some(1))));
                        handle.send(MatrixCmd::Keywords(KeywordsCmd::Add {
                            request: 1,
                            keyword: keyword.clone(),
                        }));
                    }
                    MatrixEvent::Keywords(KeywordsEvent::Done { request, result }) => {
                        assert!(result.is_ok(), "request {request}: {result:?}");
                    }
                    MatrixEvent::Keywords(KeywordsEvent::List {
                        watch, keywords, ..
                    }) => {
                        assert_eq!(watch, 1);
                        let listed = keywords.contains(&keyword);
                        if step == 1 && listed {
                            step = 2;
                            handle.send(MatrixCmd::Keywords(KeywordsCmd::Remove {
                                request: 2,
                                keyword: keyword.clone(),
                            }));
                        } else if step == 2 && !listed {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the keyword to come and go");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// A change the server never answers is given up after its budget, and told: the
    /// popup waited on it for ever in the browser.
    #[tokio::test]
    async fn a_keyword_change_the_server_never_answers_is_told_as_too_slow() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let refresh = Arc::new(Notify::new());
        let answered = tokio::time::timeout(
            Duration::from_secs(5),
            change(
                tx,
                refresh,
                78,
                Duration::from_millis(50),
                std::future::pending(),
                std::future::ready(Ok(())),
            ),
        )
        .await;
        assert!(answered.is_ok(), "the popup waited on");
        let Ok(MatrixEvent::Keywords(KeywordsEvent::Done {
            request: 78,
            result: Err(text),
        })) = rx.try_recv()
        else {
            panic!("not told");
        };
        assert_eq!(
            text,
            "Could not update the keyword: the server did not answer in time"
        );
    }

    /// A panic inside `keywords::change` delivers `KeywordsEvent::Done(Err)`
    /// and notifies `refresh` so `popup.pending` clears instead of staying wedged.
    #[tokio::test]
    async fn panicking_keyword_request_delivers_done_error() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let refresh = Arc::new(Notify::new());
        let panics = async { panic!("synthetic keyword request panic") };
        let marking = std::future::ready(Ok(()));
        change(tx, refresh.clone(), 77, BUDGET, panics, marking).await;
        let looks_again = tokio::time::timeout(Duration::from_secs(5), refresh.notified());
        assert!(looks_again.await.is_ok(), "the list is not looked at again");
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::Keywords(KeywordsEvent::Done {
                request: 77,
                result: Err(_),
            }))
        ));
    }

    /// This request is ours, so its error is there to ask, other than those of the SDK's own changes
    /// of the rules. "The server did not take the part" was told of a server that nobody reached.
    #[tokio::test]
    async fn a_keyword_that_is_not_marked_as_a_mention_says_why() {
        use crate::matrix::spaces::fake;

        let refusal = r#"{"errcode":"M_FORBIDDEN","error":"Not on a Friday"}"#;
        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(move |request| {
                let marks = request.method == "PUT" && request.path.contains("/pushrules/");
                marks.then(|| fake::Reply::Status(403, refusal.to_owned()))
            }),
        )
        .await;
        let client = fake::impatient_client(&server, Duration::from_secs(20)).await;
        let told = async |client: &Client| {
            let marking = mark_as_mention(client.clone(), "lunch".to_owned());
            marking.await.expect_err("it is not marked")
        };
        let added = "Added, but not as a mention (remove and add it again): ";
        let refused = format!("{added}not allowed (Not on a Friday)");
        assert_eq!(told(&client).await, refused);
        drop(server);
        let nobody = format!("{added}the server could not be reached");
        assert_eq!(told(&client).await, nobody);

        // Without an answer it can be marked all the same.
        for (reply, patience) in [
            (fake::Reply::Never, Duration::from_millis(300)),
            (fake::Reply::Cut, Duration::from_secs(20)),
        ] {
            let server = fake::Server::answering(
                serde_json::json!({}),
                Box::new(move |request| {
                    let marks = request.method == "PUT" && request.path.contains("/pushrules/");
                    marks.then(|| reply.clone())
                }),
            )
            .await;
            let client = fake::impatient_client(&server, patience).await;
            assert_eq!(told(&client).await, MAYBE_MARKED);
        }
    }

    #[test]
    fn a_keyword_is_told_as_no_mention_only_where_that_is_certain() {
        let http = |status| Why::Http { status, code: None };
        for (why, certain) in [
            (http(400), true),
            (http(403), true),
            (http(429), true),
            (http(408), false),
            (http(302), false),
            (http(500), false),
            (http(502), false),
            (logsafe::NO_CONNECTION, true),
            (logsafe::PLAIN_HTTP, true),
            (logsafe::TIMED_OUT, false),
            (Why::Network("timed out"), false),
            (Why::Network("request failed"), false),
            (logsafe::BROKEN_ANSWER, false),
            (logsafe::UNREADABLE_ANSWER, false),
            (Why::Io(std::io::ErrorKind::ConnectionReset), false),
            (Why::Word("token refresh"), false),
            (Why::Word("other"), false),
        ] {
            let said = unmarked(why, "a reason");
            if certain {
                assert_eq!(said, not_marked("a reason"), "{why}");
            } else {
                assert_eq!(said, MAYBE_MARKED, "{why}");
            }
        }
    }

    /// The keyword is there and notifies: "could not update it" would have the user add it again.
    #[tokio::test(start_paused = true)]
    async fn a_keyword_that_was_added_is_told_as_added_whatever_becomes_of_its_mark() {
        let marks: [futures::future::LocalBoxFuture<'_, _>; 2] = [
            Box::pin(std::future::pending()),
            Box::pin(async { panic!("a secret keyword") }),
        ];
        for marking in marks {
            let (tx, mut rx) = crate::matrix::matrix_event_channel();
            let added = std::future::ready(Ok(()));
            let changing = change(tx, Arc::default(), 79, BUDGET, added, marking);
            let told = tokio::time::timeout(Duration::from_secs(3_600), changing).await;
            assert!(told.is_ok(), "the popup waited on");
            let Ok(MatrixEvent::Keywords(KeywordsEvent::Done {
                request: 79,
                result: Err(text),
            })) = rx.try_recv()
            else {
                panic!("not told");
            };
            assert_eq!(text, MAYBE_MARKED);
            assert!(rx.try_recv().is_err(), "told once");
        }
    }
}
