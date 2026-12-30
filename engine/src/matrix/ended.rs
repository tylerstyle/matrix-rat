//! The session that the server has ended last. Its store stays until somebody logs in: so the app
//! can still have the last of its drafts written there ([`super::MatrixCmd::KeepDrafts`]), and how
//! much else went with the session. From there the next one takes both ([`super::waited`]).

use std::time::Duration;

use zeroize::Zeroizing;

use super::waited::{self, Place, Unsent};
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

/// What the store of that session has for certain, and will give to the next one.
#[derive(Default)]
pub(super) struct Kept {
    /// The places whose draft it has: whatever is not among them the app keeps.
    pub(super) places: Vec<Place>,
    /// How much else was not sent.
    pub(super) noted: bool,
}

impl Ended {
    /// This is the session that has ended.
    pub(super) fn note(&mut self, active: &session::ActiveSession) {
        let passphrase = Zeroizing::new(active.passphrase.clone());
        self.session = Some((active.target.user_id.clone(), passphrase));
    }

    /// Writes `drafts` of `user_id` into its store, and that so much else was `unsent`. Not once it
    /// is `fenced`: another page has the session then.
    pub(super) async fn keep(
        &self,
        paths: &Paths,
        user_id: &str,
        drafts: Vec<LastDraft>,
        unsent: &Unsent,
        fenced: impl Fn() -> bool,
    ) -> Kept {
        /// A login may be waiting behind it.
        const AT_MOST: Duration = Duration::from_secs(8);
        let Some((_, passphrase)) = self.session.as_ref().filter(|(user, _)| user == user_id)
        else {
            return Kept::default();
        };
        if fenced() {
            return Kept::default();
        }
        let mut kept = Kept::default();
        let written = rt::timeout(AT_MOST, async {
            let Some(store) = session::open_state_store(paths, passphrase).await? else {
                return Ok(());
            };
            let firsts = &self.firsts;
            let written =
                drafts::last::put(&store, firsts, drafts, &fenced, &mut kept.places).await;
            // (A note is read from any old store: one that the app does not hear of would be told
            // twice.)
            let noted = match self.gives_drafts {
                true => waited::note_unsent(&store, unsent, &fenced).await,
                false => Ok(false),
            };
            kept.noted = matches!(noted, Ok(true));
            let _ = store.close().await;
            written.and(noted.map(|_| ()))
        });
        let why = match written.await {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(crate::logsafe::kind_any(&err)),
            Err(_) => Some(crate::logsafe::TIMED_OUT),
        };
        if let Some(why) = why {
            tracing::warn!(%why, "could not store the last of a session that has ended");
        }
        // (What is noted by now stays so, whoever has the session: kept by the app as well it would
        // be told twice. If the limit came while it was written nobody knows, and the app keeps it:
        // rather twice than never.)
        if !self.gives_drafts || fenced() {
            kept.places.clear();
        }
        kept
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::matrix::{sqlite_store_config, test_folder};

    /// The last drafts go into the store of the session that has ended, and only of its own
    /// account, and so does how much else was lost. The app hears that it has them only where the
    /// next session gets them: not where nothing saved says so, nor once another page has the
    /// session.
    #[tokio::test]
    async fn the_last_of_a_session_is_kept_only_where_the_next_one_gets_it() {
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
        let keep = async |ended: &Ended, user: &str, text: &str, files: usize, fenced: bool| {
            let last = LastDraft {
                room_id: place.0.clone(),
                thread: None,
                text: text.to_owned(),
                below_stored: false,
            };
            let unsent = Unsent {
                files,
                ..Unsent::default()
            };
            let kept = ended
                .keep(&paths, user, vec![last], &unsent, || fenced)
                .await;
            (kept.places.len(), kept.noted)
        };
        let mut ended = Ended::default();
        let nothing = (0, false);
        assert_eq!(keep(&ended, ALICE, "no session", 1, false).await, nothing);
        let passphrase = "correct horse".to_owned();
        ended.session = Some((ALICE.to_owned(), Zeroizing::new(passphrase)));
        ended.gives_drafts = true;
        assert_eq!(keep(&ended, ALICE, "no store", 1, false).await, nothing);
        assert!(!paths.store_dir().exists(), "none is made");

        std::fs::create_dir_all(paths.store_dir()).unwrap();
        let config = sqlite_store_config(&paths, "correct horse");
        let store = matrix_sdk::SqliteStateStore::open_with_config(&config);
        let store = matrix_sdk_base::store::IntoStateStore::into_state_store(store.await.unwrap());
        let stored = async || {
            let text = drafts::read_in(&store, &place).await.unwrap();
            (text, waited::unsent_in(&store).await.files)
        };
        let bob = "@bob:localhost";
        // Whose it is, whether the next session is given it, whether another page has the session,
        // how many files; what is in the store then, and what the app hears.
        for (user, gives_drafts, fenced, text, files, there, kept) in [
            (ALICE, true, false, "hers", 0, ("hers", 0), (1, false)),
            (ALICE, true, false, "hers", 2, ("hers", 2), (1, true)),
            (bob, true, false, "his", 1, ("hers", 2), nothing),
            // (The next session takes no drafts from this store: the app keeps all of it. The note
            // would be read all the same, so it must not have the files.)
            (ALICE, false, false, "untold", 4, ("untold", 2), nothing),
            (ALICE, true, true, "elsewhere", 1, ("untold", 2), nothing),
        ] {
            ended.gives_drafts = gives_drafts;
            assert_eq!(
                keep(&ended, user, text, files, fenced).await,
                kept,
                "{text}"
            );
            let (is_there, count) = stored().await;
            assert_eq!((is_there.as_str(), count), there, "{text}");
        }

        // Another page may get the session at any moment, also right after the note was written: the
        // app hears of it if it was, and only then.
        ended.gives_drafts = true;
        let mut heard = Vec::new();
        loop {
            let before = stored().await.1;
            let looks = Cell::new(0);
            let unsent = Unsent {
                files: 1,
                ..Unsent::default()
            };
            let fenced = || {
                looks.set(looks.get() + 1);
                looks.get() > heard.len()
            };
            let kept = ended.keep(&paths, ALICE, vec![], &unsent, fenced).await;
            let count = stored().await.1 - before;
            assert_eq!(
                count,
                usize::from(kept.noted),
                "after {} looks",
                heard.len()
            );
            assert!(kept.places.is_empty());
            let was_fenced = looks.get() > heard.len();
            heard.push(kept.noted);
            if !was_fenced {
                break;
            }
        }
        assert_eq!(
            heard,
            [false, false, true, true],
            "it was closed at each look"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
