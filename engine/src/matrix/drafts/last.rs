//! The last drafts of a session that the server has ended.
//!
//! What was typed in the last second, or sent, never reached the store of that session. So the
//! app says once more what it has of each draft ([`LastDraft`]), and it is written there
//! ([`put`]). Then that store has all there is, also for a page that is loaded anew, and the next
//! login takes it from there ([`waited`]).
//!
//! Each text has one owner. The app lets go of a draft that the store has for certain, and will
//! give to the next session; every other it keeps itself. If both kept one, nobody could tell
//! later whether the two are the same text, and the user would find it twice.

use anyhow::{Result, anyhow};
use matrix_sdk_base::store::DynStateStore;

use super::list::List;
use super::{Firsts, below_stored, ids, read_in, write_in};
use crate::matrix::threads;
use crate::matrix::waited::{self, Place};

/// The last the app has of a draft as its session ends ([`crate::matrix::MatrixCmd::KeepDrafts`]).
#[derive(Clone, PartialEq, Eq)]
pub struct LastDraft {
    pub room_id: String,
    pub thread: Option<String>,
    /// Empty if it was sent or deleted.
    pub text: String,
    /// See [`crate::matrix::MatrixCmd::SaveDraft`].
    pub below_stored: bool,
}

impl LastDraft {
    /// What the store is to hold. `first`: what it held before the UI wrote anything there.
    pub fn stored(self, first: &str) -> String {
        match self.below_stored {
            true => below_stored(first, &self.text),
            false => self.text,
        }
    }
}

/// Hand-written: neither where it is nor what it says.
impl std::fmt::Debug for LastDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastDraft")
            .field("in_thread", &self.thread.is_some())
            .field("bytes", &self.text.len())
            .field("below_stored", &self.below_stored)
            .finish_non_exhaustive()
    }
}

/// Writes `drafts` into the store of the session that has ended, whose [`Firsts`] these are:
/// each takes the place of what is stored there, or goes below what the user has not seen. One
/// that cannot be written, or not be read before, does not keep the others out. Nothing is
/// written once it is `fenced`.
///
/// Into `kept` goes each place once the store is known to have its draft, and to give it to the
/// next session ([`waited`]): so what this has come to holds also if it is given up in the
/// middle. The app lets go of these; all others it keeps itself.
pub(in crate::matrix) async fn put(
    store: &DynStateStore,
    Firsts(firsts): &Firsts,
    drafts: Vec<LastDraft>,
    fenced: impl Fn() -> bool,
    kept: &mut Vec<Place>,
) -> Result<()> {
    let mut outcome = Ok(());
    let mut last = Vec::new();
    for draft in drafts {
        let place = (draft.room_id.clone(), draft.thread.clone());
        if ids(&place).is_err() {
            continue;
        }
        let first = firsts.get(&threads::key(&place.0, place.1.as_deref()));
        let there = read_in(store, &place).await.map_err(|err| {
            outcome = Err(err);
        });
        // (What it goes below has to be known.)
        let first = match (first, &there) {
            (Some(first), _) => first.clone(),
            (None, Ok(there)) => there.clone(),
            (None, Err(())) if draft.below_stored => continue,
            (None, Err(())) => String::new(),
        };
        last.push((place, draft.stored(&first), there.ok()));
    }
    let gone = |text: &str| text.trim().is_empty();
    // Nobody finds a thread's draft that is not listed; and the rooms are asked for theirs only
    // as long as there is time.
    let listed = async {
        let mut list = List::read(store).await?;
        let mut changed = false;
        for (place, ..) in last.iter().filter(|(_, text, _)| gone(text)) {
            changed |= list.remove(place);
        }
        for (place, ..) in last.iter().filter(|(_, text, _)| !gone(text)) {
            changed |= list.add(place);
        }
        if changed {
            if fenced() {
                return Err(anyhow!(FENCED));
            }
            list.write(store).await?;
        }
        anyhow::Ok(list)
    };
    let listed = listed.await.unwrap_or_else(|err| {
        outcome = Err(err);
        List::default()
    });
    for (place, text, there) in last {
        let comes_back = gone(&text) || waited::comes_back(&listed, &place, &text);
        if there.as_ref() != Some(&text) {
            if fenced() {
                return Err(anyhow!(FENCED));
            }
            if let Err(err) = write_in(store, &place, text).await {
                outcome = Err(err);
                continue;
            }
        }
        if comes_back {
            kept.push(place);
        }
    }
    outcome
}

const FENCED: &str = "another page has the session";

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use matrix_sdk::Client;
    use matrix_sdk::ruma::RoomId;

    use super::super::{StoredDrafts, testing};
    use super::*;
    use crate::matrix::left::testing::Server;

    const ROOM: &str = "!drafts:localhost";
    const OTHER: &str = "!other:localhost";
    const ROOT: &str = "$root:localhost";

    fn place(room: &str, thread: Option<&str>) -> Place {
        (room.to_owned(), thread.map(str::to_owned))
    }

    fn last((room_id, thread): Place, text: &str, below_stored: bool) -> LastDraft {
        LastDraft {
            room_id,
            thread,
            text: text.to_owned(),
            below_stored,
        }
    }

    /// The store that a session leaves, with what its rooms had.
    async fn ended(drafts: &[(Place, &str)]) -> Client {
        let server = Server {
            joined: vec![ROOM, OTHER],
            ..Server::default()
        };
        let client = server.client().await;
        for (place, text) in drafts {
            let kept = write_in(client.state_store(), place, (*text).to_owned()).await;
            kept.expect("saved");
        }
        client
    }

    async fn stored(client: &Client, place: Place) -> String {
        let there = read_in(client.state_store(), &place).await;
        there.expect("it can be read")
    }

    /// Whether it all went well, and what the store has for certain.
    async fn put(client: &Client, firsts: &Firsts, drafts: Vec<LastDraft>) -> (bool, Vec<Place>) {
        let mut kept = Vec::new();
        let store = client.state_store();
        let put = super::put(store, firsts, drafts, || false, &mut kept).await;
        (put.is_ok(), kept)
    }

    async fn listed(client: &Client) -> Vec<Place> {
        let list = List::read(client.state_store()).await;
        list.expect("it can be read").places()
    }

    /// The last the app has of its drafts goes into the store of the session that has ended: in
    /// place of what is there, or below what the user has not seen, whatever the worker had
    /// stored below that before. What was sent goes, and nobody else's draft does.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_drafts_go_into_the_store_of_a_session_that_has_ended() {
        let room = || place(ROOM, None);
        // Nothing was written there in this session.
        let none = Firsts::default();
        let client = ended(&[(place(OTHER, None), "another")]).await;
        for (there, text, below, after) in [
            ("old", "new", true, "old\n\nnew"),
            ("old\n\nnew", "new", true, "old\n\nnew"),
            ("old", "new", false, "new"),
            ("new", "new", false, "new"),
            ("old", "", false, ""),
            ("old", "", true, "old"),
            ("", "new", true, "new"),
        ] {
            let kept = write_in(client.state_store(), &room(), there.to_owned()).await;
            kept.expect("saved");
            let said = put(&client, &none, vec![last(room(), text, below)]).await;
            assert_eq!(said, (true, vec![room()]));
            assert_eq!(stored(&client, room()).await, after);
        }

        // Something was, below what the user has not seen.
        let client = ended(&[(room(), "old")]).await;
        let its = client.get_room(&RoomId::parse(ROOM).expect("a room id"));
        let its = its.expect("the account is in the room");
        let mut drafts = StoredDrafts::default();
        let saved = drafts.save(&its, None, "ne".to_owned(), true).await;
        saved.expect("saved");
        assert_eq!(stored(&client, room()).await, "old\n\nne");
        put(&client, &drafts.firsts(), vec![last(room(), "new", true)]).await;
        assert_eq!(stored(&client, room()).await, "old\n\nnew");

        // One whose name is none keeps nobody else out.
        let thread = place(ROOM, Some(ROOT));
        let no_thread = last(place(ROOM, Some("no event id")), "lost", false);
        let in_thread = last(thread.clone(), "in the thread", false);
        let said = put(&client, &none, vec![no_thread, in_thread]).await;
        assert_eq!(said, (true, vec![thread.clone()]));
        assert_eq!(stored(&client, thread.clone()).await, "in the thread");

        // Another page has the session: nothing is written any more.
        let late = vec![last(thread.clone(), "too late", false)];
        let mut kept = Vec::new();
        let store = client.state_store();
        let put = super::put(store, &none, late, || true, &mut kept).await;
        assert!(put.is_err() && kept.is_empty());
        assert_eq!(stored(&client, thread).await, "in the thread");
    }

    /// The app lets go only of what the store has for certain: a draft that cannot be read or
    /// written there is not named, and keeps no other out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_the_store_refuses_is_not_said_to_be_kept() {
        let (room, other) = (place(ROOM, None), place(OTHER, None));
        for (does, below, refused_too) in [
            ("write", false, "old"),
            ("read", true, "old"),
            // (What it replaces need not be known.)
            ("read", false, "mine"),
        ] {
            let client = ended(&[(room.clone(), "old")]).await;
            testing::refuse(client.state_store(), &[(does, ROOM)]).await;
            let drafts = vec![
                last(room.clone(), "mine", below),
                last(other.clone(), "here", true),
            ];
            let (well, kept) = put(&client, &Firsts::default(), drafts).await;
            assert!(!well);
            let both = vec![room.clone(), other.clone()];
            let is_kept = refused_too == "mine";
            assert_eq!(kept, both[usize::from(!is_kept)..], "{does}, {below}");
            testing::refuse(client.state_store(), &[]).await;
            assert_eq!(stored(&client, other.clone()).await, "here");
            assert_eq!(stored(&client, room.clone()).await, refused_too);
        }
    }

    /// Nobody would find the draft of a thread that is not on the list, also not one that was
    /// stored just so before. And it leaves the list as it is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_is_kept_only_where_the_list_names_it() {
        let (room, thread) = (place(ROOM, None), place(ROOM, Some(ROOT)));
        let client = ended(&[(thread.clone(), "of a thread")]).await;
        let drafts = || {
            vec![
                last(room.clone(), "of a room", false),
                last(thread.clone(), "of a thread", false),
                last(place(OTHER, None), "", false),
            ]
        };
        testing::refuse(client.state_store(), &[("write", "list")]).await;
        let (well, kept) = put(&client, &Firsts::default(), drafts()).await;
        assert!(!well);
        assert_eq!(kept, [place(OTHER, None)], "there is no draft to be found");
        testing::refuse(client.state_store(), &[]).await;
        assert_eq!(listed(&client).await, []);
        let (well, kept) = put(&client, &Firsts::default(), drafts()).await;
        assert!(well && kept.len() == 3);
        assert_eq!(listed(&client).await, [room.clone(), thread.clone()]);
        let sent = vec![last(thread.clone(), "", false)];
        assert_eq!(
            put(&client, &Firsts::default(), sent).await,
            (true, vec![thread])
        );
        assert_eq!(listed(&client).await, [room]);
    }

    /// The time was up while one was being written: nobody knows whether that came to anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_is_still_being_written_is_not_said_to_be_kept() {
        let client = ended(&[]).await;
        let store = client.state_store();
        testing::refuse(store, &[("hang", OTHER)]).await;
        let drafts = vec![
            last(place(ROOM, None), "first", false),
            last(place(OTHER, None), "second", false),
            last(place(ROOM, Some(ROOT)), "third", false),
        ];
        let mut kept = Vec::new();
        let firsts = Firsts::default();
        let writes = super::put(store, &firsts, drafts, || false, &mut kept);
        let written = tokio::time::timeout(Duration::from_millis(500), writes).await;
        assert!(written.is_err());
        assert_eq!(kept, [place(ROOM, None)]);
    }

    /// The next store may have no room for it below all that waited.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_may_be_too_long_to_come_back_is_not_said_to_be_kept() {
        let client = ended(&[]).await;
        for (len, comes_back) in [(100_000, true), (200_000, false)] {
            let long = last(place(ROOM, None), &"x".repeat(len), false);
            let (well, kept) = put(&client, &Firsts::default(), vec![long]).await;
            assert_eq!((well, kept.len() == 1), (true, comes_back));
            assert_eq!(stored(&client, place(ROOM, None)).await.len(), len);
        }
    }
}
