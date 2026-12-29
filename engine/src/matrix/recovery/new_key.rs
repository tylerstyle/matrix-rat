//! A recovery key is made, and the user gets it.
//!
//! From the moment the server has a new key, the account's secrets are locked with it, and only
//! this device knows it. So nothing may take it from the user any more: no limit of time, no
//! panic, and nothing that goes wrong while the rest is put in order.
//!
//! [`make`] is the one place where that is seen to. It has three parts, each with a limit and a
//! catch of its own:
//!
//! 1. What has to be right before (`before`). There is no key yet: what goes wrong is the answer.
//! 2. The making. The key is thought up here and handed to the SDK, not the other way round: so it
//!    is known also when the SDK is cut off, or reports a failure, after the server took the key.
//!    The server is asked then whose key the account has ([`is_the_accounts`]).
//! 3. What there is to put in order after it (`after`). The key stays outside of that. A step that
//!    does not succeed, panics or takes too long is said next to the key
//!    (`old_key_left` of [`RecoveryOutcome::Done`]) and changes nothing else.
//!
//! What it returns is a [`Made`], which nobody else can build. That keeps a limit or a catch from
//! being put around the whole of it by accident: whoever cuts it off needs something to say
//! instead (see [`answer`](super::answer)), and has nothing.
//!
//! In the browser a panic cannot be caught: it ends the page (see [`crate::crash`]), and the key
//! with it, like an app that is killed. For both the key is marked as not saved before it is made
//! ([`mark_key_unconfirmed`]), and the next start offers a new one.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::recovery::RecoveryError;
use matrix_sdk_base::crypto::secret_storage::SecretStorageKey;

use super::{RecoveryKey, RecoveryOutcome, failed, keep_only_new_key, mark_key_unconfirmed};
use crate::matrix::answer::{Missed, caught_within};
use crate::matrix::requests::{self, BOTH_TRIES, MANY_REQUESTS};

/// For one step after the key is there: some twelve requests at most, a bit more than half of what
/// the making takes. Shorter than [`MANY_REQUESTS`], as the key waits for it unseen, and closing
/// the app now would lose it; long enough for a server that is slow with each request and gets
/// through the making in its time.
const AFTERWARDS: Duration = Duration::from_secs(300);

/// Which recovery key is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) enum Which {
    /// The account's first one: recovery is set up.
    First,
    /// One in the place of another, which is to open nothing any more.
    Another,
}

/// How the user is told of each.
impl Which {
    fn what(self) -> &'static str {
        match self {
            Self::First => "set up recovery",
            Self::Another => "make a new recovery key",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::First => "recovery was set up",
            Self::Another => "a new recovery key was made",
        }
    }

    fn panicked(self) -> RecoveryOutcome {
        RecoveryOutcome::Failed(
            match self {
                Self::First => "Setting up recovery failed unexpectedly.",
                Self::Another => "Resetting the recovery key failed unexpectedly.",
            }
            .to_owned(),
        )
    }
}

/// What came of [`make`], which is the only one to build it (see the head of this file).
#[must_use]
pub(in crate::matrix) struct Made<R> {
    outcome: RecoveryOutcome,
    rest: Option<R>,
}

impl<R> Made<R> {
    fn no_key(outcome: RecoveryOutcome) -> Self {
        let rest = None;
        Self { outcome, rest }
    }

    /// What the user is told, and what `after` left to be done once that is out.
    pub(in crate::matrix) fn told(self) -> (RecoveryOutcome, Option<R>) {
        (self.outcome, self.rest)
    }
}

/// Makes a recovery key for the account. See the head of this file for what `before` and `after`
/// are, and why they are apart.
///
/// `after` gets the key and what `before` found out. It returns whether the old key opens nothing
/// any more of what it sees to, and what is left to do once the user has the new one.
pub(in crate::matrix) async fn make<B, R, After>(
    client: &Client,
    which: Which,
    before: impl Future<Output = Result<B, RecoveryOutcome>>,
    after: impl FnOnce(RecoveryKey, B) -> After,
) -> Made<R>
where
    After: Future<Output = (bool, Option<R>)>,
{
    let missed = |missed| {
        Err(match missed {
            Missed::Panicked => which.panicked(),
            Missed::Late => RecoveryOutcome::Failed(requests::late(which.what())),
        })
    };
    let before = caught_within("recovery::before_new_key", MANY_REQUESTS, missed, before);
    let found = match before.await {
        Ok(found) => found,
        Err(outcome) => return Made::no_key(outcome),
    };
    let key = match key_on_server(client, which).await {
        Ok(key) => key,
        Err(outcome) => return Made::no_key(outcome),
    };
    let (locked, known) = (key.clone(), key.clone());
    let removing = async {
        // (Before a first key there is no old one.)
        which == Which::First || keep_only_new_key(client, &locked).await
    };
    let after = async move { after(known, found).await };
    with_key(key, which, removing, after).await
}

/// There is a new `key`: it is told whatever becomes of the rest. `removing` takes the old copies
/// off the server, and says whether none is left; for `after` see [`make`].
async fn with_key<R>(
    key: RecoveryKey,
    which: Which,
    removing: impl Future<Output = bool>,
    after: impl Future<Output = (bool, Option<R>)>,
) -> Made<R> {
    let removed = afterwards("recovery::keep_only_new_key", false, removing).await;
    if !removed {
        tracing::warn!("the secrets locked with the old recovery key could not all be removed");
    }
    let (done, rest) = afterwards("recovery::after_new_key", (false, None), after).await;
    let old_key_left = which == Which::Another && !(removed && done);
    let outcome = RecoveryOutcome::Done { key, old_key_left };
    Made { outcome, rest }
}

/// Does `step`, one of those that follow a key the server has. `missed` stands for its result if
/// it panics or takes too long.
async fn afterwards<R>(label: &'static str, missed: R, step: impl Future<Output = R>) -> R {
    caught_within(label, AFTERWARDS, |_| missed, step).await
}

/// Has the SDK make a recovery key: a new secret storage key, with every secret of this device
/// stored under it, and for the first one the key backup. Only if the server does not have it, or
/// does not say, there is none.
async fn key_on_server(client: &Client, which: Which) -> Result<RecoveryKey, RecoveryOutcome> {
    let key = SecretStorageKey::new();
    let making = async {
        // Just before the key is made, not before what may stop short of it (a password
        // wanted, a backup there): an app that ends before the key is said to be saved
        // offers a new one at its next start.
        mark_key_unconfirmed(client).await;
        let recovery = client.encryption().recovery();
        let made = match which {
            Which::First => recovery.enable().with_key(&key).await,
            Which::Another => recovery.reset_key().with_key(&key).await,
        };
        match made {
            Ok(key) => Ok(RecoveryKey::new(key)),
            Err(RecoveryError::BackupExistsOnServer) => Err(RecoveryOutcome::BackupExists),
            Err(err) => Err(failed(&format!("Could not {}", which.what()), &err)),
        }
    };
    let missed = |missed| {
        Err(match missed {
            Missed::Panicked => which.panicked(),
            Missed::Late => RecoveryOutcome::Failed(requests::unsure(which.done())),
        })
    };
    let made = caught_within("recovery::make_key", MANY_REQUESTS, missed, making).await;
    if !matches!(made, Err(RecoveryOutcome::Failed(_))) {
        return made;
    }
    match is_the_accounts(client, &key).await {
        // The SDK names the key as the account's last of all, once every secret is under it. What
        // failed after that was only a look at what there is now.
        Some(true) => {
            tracing::warn!("the server has the new recovery key all the same");
            Ok(RecoveryKey::new(key.to_base58()))
        }
        Some(false) => made,
        // "Could not" would say more than is known.
        None => Err(RecoveryOutcome::Failed(format!(
            "It is not known whether {}: the server could not be asked",
            which.done()
        ))),
    }
}

/// Whether `key` is what the account's recovery opens with. `None`: the server did not say.
async fn is_the_accounts(client: &Client, key: &SecretStorageKey) -> Option<bool> {
    let asking = async {
        let storage = client.encryption().secret_storage();
        let named = storage.fetch_default_key_id().await.ok()?;
        let named = named.and_then(|named| named.deserialize().ok());
        Some(named.is_some_and(|named| named.key_id == key.key_id()))
    };
    caught_within("recovery::which_key", BOTH_TRIES, |_| None, asking).await
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use futures::future::LocalBoxFuture;
    use serde_json::json;

    use super::*;
    use crate::matrix::spaces::fake::{self, Reply, Request, Server};

    const DEFAULT_KEY: &str = "m.secret_storage.default_key";

    /// A server that keeps the account's data, and a client signed in to it. `trouble` has the
    /// first say on what is asked of that data; it is told whether the account has a key by then.
    async fn account(
        trouble: impl Fn(&Request, bool) -> Option<Reply> + Send + Sync + 'static,
    ) -> (Server, Client) {
        let data = Mutex::new(BTreeMap::<String, String>::new());
        let answer = move |request: &Request| {
            let (_, kind) = request.path.rsplit_once("/account_data/")?;
            let mut data = data.lock().unwrap();
            let there = data.contains_key(DEFAULT_KEY);
            let puts = request.method == "PUT";
            let reply = trouble(request, there);
            if puts && !matches!(reply, Some(Reply::Status(403, _))) {
                data.insert(kind.to_owned(), request.body.clone());
            }
            reply.or_else(|| {
                Some(match data.get(kind) {
                    _ if puts => Reply::Json("{}".to_owned()),
                    Some(content) => Reply::Json(content.clone()),
                    None => Reply::Status(404, error("M_NOT_FOUND")),
                })
            })
        };
        let server = Server::answering(json!({}), Box::new(answer)).await;
        let client = fake::client(&server).await;
        (server, client)
    }

    fn error(code: &str) -> String {
        json!({ "errcode": code, "error": "-" }).to_string()
    }

    fn is(request: &Request, method: &str, kind: &str) -> bool {
        request.method == method && request.path.ends_with(kind)
    }

    /// Makes another recovery key there, with nothing to do before or after.
    async fn another(client: &Client) -> RecoveryOutcome {
        let ready = std::future::ready(Ok(()));
        let nothing = |_, ()| std::future::ready((true, None::<()>));
        make(client, Which::Another, ready, nothing).await.told().0
    }

    /// The one that the server has.
    async fn opens(client: &Client, outcome: &RecoveryOutcome) -> bool {
        let RecoveryOutcome::Done { key, .. } = outcome else {
            return false;
        };
        crate::matrix::recovery::open_new_key(client, key)
            .await
            .is_some()
    }

    #[tokio::test]
    async fn a_new_recovery_key_is_the_one_the_server_has() {
        let (_server, client) = account(|_, _| None).await;
        let outcome = another(&client).await;
        assert!(matches!(
            outcome,
            RecoveryOutcome::Done {
                old_key_left: false,
                ..
            }
        ));
        assert!(opens(&client, &outcome).await);
    }

    /// The SDK looks at how things stand once the key is made, and returns what goes wrong with
    /// that in place of the key, which would be lost: the account locked with a key nobody has.
    #[tokio::test]
    async fn a_key_the_server_has_is_told_though_the_sdk_reports_a_failure() {
        // The look after it is refused, once.
        let refused = Mutex::new(false);
        let (_server, client) = account(move |request, there| {
            let mut refused = refused.lock().unwrap();
            let now = there && !*refused && is(request, "GET", DEFAULT_KEY);
            *refused |= now;
            now.then(|| Reply::Status(403, error("M_FORBIDDEN")))
        })
        .await;
        assert!(opens(&client, &another(&client).await).await);

        // It takes the key, and the answer to that is lost.
        let (_server, client) = account(|request, _| {
            is(request, "PUT", DEFAULT_KEY).then(|| Reply::Status(400, error("M_UNKNOWN")))
        })
        .await;
        assert!(opens(&client, &another(&client).await).await);
    }

    #[tokio::test]
    async fn a_key_the_server_does_not_take_is_no_key() {
        let (_server, client) = account(|request, _| {
            is(request, "PUT", DEFAULT_KEY).then(|| Reply::Status(403, error("M_FORBIDDEN")))
        })
        .await;
        match another(&client).await {
            RecoveryOutcome::Failed(why) => {
                assert!(
                    why.starts_with("Could not make a new recovery key"),
                    "{why}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// The server took the key and says nothing from then on. "Could not make one" would have the
    /// user rely on the old key, which is not the account's any more.
    #[tokio::test]
    async fn a_key_is_not_told_as_refused_where_the_server_does_not_say() {
        let (_server, client) = account(|request, there| {
            if is(request, "PUT", DEFAULT_KEY) {
                return Some(Reply::Status(400, error("M_UNKNOWN")));
            }
            let asks = there && is(request, "GET", DEFAULT_KEY);
            asks.then(|| Reply::Status(403, error("M_FORBIDDEN")))
        })
        .await;
        match another(&client).await {
            RecoveryOutcome::Failed(why) => assert_eq!(
                why,
                "It is not known whether a new recovery key was made: the server could not be asked"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// What goes wrong with what is done around a key.
    fn troubles<'a, T: 'a>() -> [LocalBoxFuture<'a, T>; 2] {
        [
            Box::pin(std::future::pending()),
            Box::pin(async { panic!("a secret key") }),
        ]
    }

    /// What is told of a key that was made, and what is left to do once it is.
    async fn told(
        which: Which,
        removing: impl Future<Output = bool>,
        after: impl Future<Output = (bool, Option<u8>)>,
    ) -> (RecoveryOutcome, Option<u8>) {
        let key = RecoveryKey::new("EsTx".to_owned());
        let made = with_key(key, which, removing, after);
        let made = tokio::time::timeout(Duration::from_secs(3_600), made).await;
        made.expect("the key is not told").told()
    }

    /// The old key opens the account still, and that is said next to the new one.
    #[tokio::test(start_paused = true)]
    async fn a_key_is_told_whatever_becomes_of_the_steps_after_it() {
        let mut all = Vec::new();
        for removing in troubles() {
            let after = std::future::ready((true, Some(7)));
            all.push(told(Which::Another, removing, after).await);
        }
        for after in troubles() {
            all.push(told(Which::Another, std::future::ready(true), after).await);
        }
        for (outcome, _) in &all {
            assert!(
                matches!(outcome, RecoveryOutcome::Done { key, old_key_left: true }
                    if key.as_str() == "EsTx"),
                "{outcome:?}"
            );
        }
        // One step that went wrong does not take the next one away.
        let rest: Vec<_> = all.into_iter().map(|(_, rest)| rest).collect();
        assert_eq!(rest, [Some(7), Some(7), None, None]);
    }

    #[tokio::test(start_paused = true)]
    async fn no_old_key_is_spoken_of_next_to_the_first_one() {
        for after in troubles() {
            let (outcome, _) = told(Which::First, std::future::ready(true), after).await;
            assert!(matches!(
                outcome,
                RecoveryOutcome::Done {
                    old_key_left: false,
                    ..
                }
            ));
        }
    }

    /// Before the key: nothing is made, and what went wrong is the answer.
    #[tokio::test]
    async fn no_key_is_made_where_what_comes_before_it_does_not_succeed() {
        let (server, client) = account(|_, _| None).await;
        tokio::time::pause();
        for before in troubles::<Result<(), RecoveryOutcome>>() {
            let nothing = |_, ()| std::future::ready((true, None::<()>));
            let made = make(&client, Which::First, before, nothing).await;
            assert!(matches!(made.told().0, RecoveryOutcome::Failed(_)));
        }
        let asked = server.requests();
        assert!(!asked.iter().any(|request| request.method == "PUT"));
    }
}
