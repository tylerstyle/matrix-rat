//! The session that the server has ended last. Its store stays until somebody logs in: so the app
//! can still have the last of its drafts written there ([`super::MatrixCmd::KeepDrafts`]), from
//! where the next session takes them ([`super::waited`]).

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use zeroize::Zeroizing;

use super::waited::{self, Place};
use super::{LastDraft, drafts, session};
use crate::paths::Paths;
use crate::rt;

/// That session, until another begins.
#[derive(Default)]
pub(super) struct Ended {
    /// Its account, and the passphrase of its stores.
    session: Option<(String, Zeroizing<String>)>,
    /// What is saved of it says that its drafts come back in a later session
    /// (`Saved::gives_drafts`). Else nobody would look for them once its store is set aside.
    pub(super) gives_drafts: bool,
    /// What its store had where the user wrote before they were told of it.
    pub(super) firsts: drafts::Firsts,
}

impl Ended {
    /// This is the session that has ended.
    pub(super) fn note(&mut self, active: &session::ActiveSession) {
        let passphrase = Zeroizing::new(active.passphrase.clone());
        self.session = Some((active.target.user_id.clone(), passphrase));
    }

    /// Writes `drafts` of `user_id` into its store. Gives the places whose draft that has for
    /// certain now, and will give: whatever is not among them the app keeps.
    pub(super) async fn keep(
        &self,
        paths: &Paths,
        user_id: &str,
        drafts: Vec<LastDraft>,
        fence: &AtomicBool,
    ) -> Vec<Place> {
        /// A login may be waiting behind it.
        const AT_MOST: Duration = Duration::from_secs(8);
        let Some((_, passphrase)) = self.session.as_ref().filter(|(user, _)| user == user_id)
        else {
            return Vec::new();
        };
        if waited::fenced(fence) {
            return Vec::new();
        }
        let mut kept = Vec::new();
        let written = rt::timeout(AT_MOST, async {
            let Some(store) = session::open_state_store(paths, passphrase).await? else {
                return Ok(());
            };
            let fenced = || waited::fenced(fence);
            let firsts = &self.firsts;
            let written = drafts::last::put(&store, firsts, drafts, fenced, &mut kept).await;
            let _ = store.close().await;
            written
        });
        let why = match written.await {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(crate::logsafe::kind_any(&err)),
            Err(_) => Some(crate::logsafe::TIMED_OUT),
        };
        if let Some(why) = why {
            tracing::warn!(%why, "could not store the last drafts of a session that has ended");
        }
        if !self.gives_drafts || waited::fenced(fence) {
            kept.clear();
        }
        kept
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::matrix::{sqlite_store_config, test_folder};

    /// The last drafts go into the store of the session that has ended, and only of its own
    /// account. The app hears that it has them only where the next session gets them: not where
    /// nothing saved says so, nor once another page has the session.
    #[tokio::test]
    async fn the_last_drafts_are_kept_only_where_the_next_session_gets_them() {
        const ALICE: &str = "@alice:localhost";
        let root = test_folder("ended-keeps");
        let paths = Paths {
            config_dir: root.clone(),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let place = ("!room:localhost".to_owned(), None);
        let keep = async |ended: &Ended, user: &str, text: &str, fenced: bool| {
            let last = LastDraft {
                room_id: place.0.clone(),
                thread: None,
                text: text.to_owned(),
                below_stored: false,
            };
            let fence = AtomicBool::new(fenced);
            ended.keep(&paths, user, vec![last], &fence).await
        };
        let mut ended = Ended::default();
        assert!(keep(&ended, ALICE, "no session", false).await.is_empty());
        let passphrase = "correct horse".to_owned();
        ended.session = Some((ALICE.to_owned(), Zeroizing::new(passphrase)));
        ended.gives_drafts = true;
        assert!(keep(&ended, ALICE, "no store", false).await.is_empty());
        assert!(!paths.store_dir().exists(), "none is made");

        std::fs::create_dir_all(paths.store_dir()).unwrap();
        let config = sqlite_store_config(&paths, "correct horse");
        let store = matrix_sdk::SqliteStateStore::open_with_config(&config);
        let store = matrix_sdk_base::store::IntoStateStore::into_state_store(store.await.unwrap());
        let stored = async || drafts::read_in(&store, &place).await.unwrap();
        for (user, gives_drafts, fenced, text, is_there, is_kept) in [
            (ALICE, true, false, "hers", "hers", true),
            ("@bob:localhost", true, false, "his", "hers", false),
            (
                ALICE,
                false,
                false,
                "nobody is told",
                "nobody is told",
                false,
            ),
            (
                ALICE,
                true,
                true,
                "of another page",
                "nobody is told",
                false,
            ),
        ] {
            ended.gives_drafts = gives_drafts;
            let kept = keep(&ended, user, text, fenced).await;
            assert_eq!(stored().await, is_there);
            assert_eq!(kept.len(), usize::from(is_kept), "{text}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
