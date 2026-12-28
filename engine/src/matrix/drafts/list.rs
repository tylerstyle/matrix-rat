//! Which rooms and threads of an account have a draft here. The store knows a draft only by a
//! hash of its room and thread: who names the place gets it, but nobody can ask which places
//! there are. All rooms can be asked one after the other; the threads cannot, as nothing says
//! which there are. So the places are written down in the same store, each before its first
//! draft is.
//!
//! The list may name a place whose draft is gone, never the other way round, but for the drafts
//! of a build that kept no list: those of rooms are found by asking ([`Listed::places`],
//! [`all_in`]), those of threads once the user opens them.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::{Client, RoomState};
use matrix_sdk_base::store::{DynStateStore, RoomLoadSettings};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::read_in;
use crate::logsafe;
use crate::matrix::waited::{self, Place};
use crate::time::Instant;

/// Where it is kept in the store.
const LIST: &[u8] = b"matrix-rat.drafts";
/// The most places it names. Past that a room is not named, which is found all the same, and of
/// the threads the one that was named first goes.
const MOST: usize = 1000;
/// The most of it that is written and read: more than it can hold, even if every byte of the ids
/// (255 at most) is one that JSON writes as six.
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(in crate::matrix) struct List {
    places: Vec<Place>,
    /// Every room was asked once, so that one that is not named has none.
    rooms_asked: bool,
}

impl List {
    /// The one in the store. One that this build cannot read is none: the rooms are asked again.
    pub(in crate::matrix) async fn read(store: &DynStateStore) -> Result<Self> {
        let Some(bytes) = store.get_custom_value(LIST).await? else {
            return Ok(Self::default());
        };
        if bytes.len() <= MAX_BYTES
            && let Ok(list) = serde_json::from_slice(&bytes)
        {
            return Ok(list);
        }
        tracing::warn!("the list of drafts is damaged: it is made anew");
        Ok(Self::default())
    }

    pub(in crate::matrix) async fn write(&self, store: &DynStateStore) -> Result<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_BYTES {
            return Err(anyhow!("the list of drafts is too long"));
        }
        store.set_custom_value_no_read(LIST, bytes).await?;
        Ok(())
    }

    /// Names `place`. Whether that changes the list.
    pub(in crate::matrix) fn add(&mut self, place: &Place) -> bool {
        if self.places.contains(place) {
            return false;
        }
        if self.places.len() >= MOST {
            let room = self.places.iter().position(|(_, thread)| thread.is_none());
            // (What is not named any more is to be asked for.)
            self.rooms_asked = false;
            match room {
                Some(room) => drop(self.places.remove(room)),
                None if place.1.is_none() => return false,
                None => drop(self.places.remove(0)),
            }
        }
        self.places.push(place.clone());
        true
    }

    fn remove(&mut self, place: &Place) {
        self.places.retain(|named| named != place);
    }

    #[cfg(test)]
    pub(in crate::matrix) fn places(&self) -> Vec<Place> {
        self.places.clone()
    }
}

/// The list of the running session's store, for those who store drafts and those who look for
/// them.
#[derive(Clone, Default)]
pub struct Listed(Arc<Mutex<Known>>);

#[derive(Default)]
struct Known {
    /// As it is in the store, but for places whose draft is gone. None until it is read.
    list: Option<List>,
    /// The rooms still to be asked, where not all were.
    rooms: Option<Vec<OwnedRoomId>>,
}

impl Known {
    async fn list(&mut self, store: &DynStateStore) -> Result<&mut List> {
        if self.list.is_none() {
            self.list = Some(List::read(store).await?);
        }
        self.list.as_mut().ok_or_else(|| anyhow!("no list"))
    }

    /// Has the store name `place`.
    async fn name(&mut self, store: &DynStateStore, place: &Place) -> Result<()> {
        let list = self.list(store).await?;
        let before = list.clone();
        if list.add(place)
            && let Err(err) = list.write(store).await
        {
            // The next draft there tries again.
            *list = before;
            return Err(err);
        }
        Ok(())
    }
}

impl Listed {
    /// Does `save`, which stores a draft for `place`, once the list names that. Nobody takes it
    /// off the list meanwhile. (A list that cannot be written keeps no draft out of the store.)
    pub async fn with<T>(
        &self,
        store: &DynStateStore,
        place: &Place,
        save: impl Future<Output = T>,
    ) -> T {
        let mut known = self.0.lock().await;
        if let Err(err) = known.name(store, place).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not list a draft");
        }
        save.await
    }

    /// Names a place where a draft was found.
    pub async fn found(&self, store: &DynStateStore, place: &Place) {
        self.with(store, place, std::future::ready(())).await;
    }

    /// The rooms and threads that have a draft: of those on the list, of `also`, and of all
    /// rooms, which are asked the first time ever, for older builds kept no list. That goes
    /// on until `until`, and a later call goes on where this one ended.
    pub(in crate::matrix) async fn places(
        &self,
        client: &Client,
        also: Vec<Place>,
        until: Instant,
        fence: &AtomicBool,
    ) -> Result<Vec<Place>> {
        let store = client.state_store();
        let mut named = self.0.lock().await.list(store).await?.places.clone();
        named.extend(also);
        let (mut seen, mut there) = (HashSet::new(), Vec::new());
        for place in named {
            if !seen.insert(place.clone()) {
                continue;
            }
            // (Held for one place at a time: a draft may be waiting to be stored.)
            let mut known = self.0.lock().await;
            // (No build writes ids into a list that are none.)
            let is_one = super::ids(&place).is_ok();
            if is_one && !read_in(store, &place).await?.trim().is_empty() {
                there.push(place);
            } else {
                known.list(store).await?.remove(&place);
            }
        }
        while Instant::now() < until {
            let mut known = self.0.lock().await;
            if known.list(store).await?.rooms_asked {
                break;
            }
            let rooms = known.rooms.get_or_insert_with(|| {
                let rooms = client.rooms().into_iter();
                let rooms = rooms.filter(|room| may_have_one(room.state()));
                rooms.map(|room| room.room_id().to_owned()).collect()
            });
            let Some(room) = rooms.last() else {
                // (Should the list become too long, they are asked anew.)
                known.rooms = None;
                let list = known.list(store).await?;
                list.rooms_asked = true;
                if !waited::fenced(fence) {
                    list.write(store).await?;
                }
                break;
            };
            let place = (room.to_string(), None);
            let has_one = !read_in(store, &place).await?.trim().is_empty();
            rooms.pop();
            if has_one && known.list(store).await?.add(&place) && !seen.contains(&place) {
                there.push(place);
            }
        }
        Ok(there)
    }
}

/// Whether a room the account is in like that can have a draft: one that was left has none any
/// more ([`super::forget`]).
fn may_have_one(state: RoomState) -> bool {
    match state {
        RoomState::Joined | RoomState::Invited | RoomState::Knocked => true,
        RoomState::Left | RoomState::Banned => false,
    }
}

/// Which rooms are asked beside the places on the list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) enum Ask {
    /// All, whatever the list says: an older build may have had the store since.
    All,
    /// All, unless that was done once.
    Once,
}

/// The drafts of `places` in a store, those of them that have one.
pub(in crate::matrix) async fn those_of(
    store: &DynStateStore,
    places: Vec<Place>,
) -> Result<Vec<(Place, String)>> {
    let mut found = Vec::new();
    for place in places {
        // (No build writes ids into a list that are none.)
        if super::ids(&place).is_err() {
            continue;
        }
        let draft = read_in(store, &place).await?;
        if !draft.trim().is_empty() {
            found.push((place, draft));
        }
    }
    Ok(found)
}

/// The drafts in the store of a session that has ended, each with its place: those of `also` and
/// of the list, and then those of the rooms, as far as they can be asked until `until`.
pub(in crate::matrix) async fn all_in(
    store: &DynStateStore,
    also: Vec<Place>,
    ask: Ask,
    until: Instant,
) -> Result<Vec<(Place, String)>> {
    let list = List::read(store).await?;
    let mut named = also;
    named.extend(list.places);
    let mut seen = HashSet::new();
    named.retain(|place| seen.insert(place.clone()));
    let mut found = those_of(store, named).await?;
    if list.rooms_asked && ask == Ask::Once {
        return Ok(found);
    }
    let left = until.saturating_duration_since(Instant::now());
    let all = RoomLoadSettings::All;
    let Ok(rooms) = crate::rt::timeout(left, store.get_room_infos(&all)).await else {
        tracing::warn!(why = %logsafe::TIMED_OUT, "could not ask the rooms for their drafts");
        return Ok(found);
    };
    for room in rooms? {
        let place = (room.room_id().to_string(), None);
        if !may_have_one(room.state()) || seen.contains(&place) {
            continue;
        }
        // (More than can come back.)
        if found.len() >= MOST {
            break;
        }
        if Instant::now() >= until {
            tracing::warn!(why = %logsafe::TIMED_OUT, "could not ask all rooms for their drafts");
            break;
        }
        found.extend(those_of(store, vec![place]).await?);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::matrix::drafts::write_in;
    use crate::matrix::left::testing::Server;

    const ROOM: &str = "!drafts:localhost";
    const OTHER: &str = "!other:localhost";

    fn place(room: &str, thread: Option<&str>) -> Place {
        (room.to_owned(), thread.map(str::to_owned))
    }

    async fn session() -> Client {
        let server = Server {
            joined: vec![ROOM, OTHER],
            ..Server::default()
        };
        server.client().await
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    async fn keep(store: &DynStateStore, place: &Place, text: &str) {
        let kept = write_in(store, place, text.to_owned()).await;
        kept.expect("saved");
    }

    /// A list that is cut or damaged, or too long to be one, is none, and is written anew. So
    /// is one of a later build, as far as this one can read it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_list_is_made_anew() {
        let client = session().await;
        let store = client.state_store();
        let mut list = List::default();
        assert!(list.add(&place(ROOM, Some("$root:localhost"))));
        assert!(!list.add(&place(ROOM, Some("$root:localhost"))));
        list.rooms_asked = true;
        list.write(store).await.expect("saved");
        assert!(List::read(store).await.expect("it can be read") == list);
        let mut long = serde_json::to_vec(&list).expect("a list");
        long.resize(MAX_BYTES + 1, b' ');
        for damaged in [b"{\"places\":[".to_vec(), b"no list".to_vec(), long] {
            let there = store.set_custom_value_no_read(LIST, damaged);
            there.await.expect("saved");
            assert!(List::read(store).await.expect("it can be read") == List::default());
        }
        let later = br#"{"places":[["!a:x",null]],"rooms_asked":true,"later":[1]}"#;
        let there = store.set_custom_value_no_read(LIST, later.to_vec());
        there.await.expect("saved");
        let list = List::read(store).await.expect("it can be read");
        assert_eq!(list.places, [place("!a:x", None)]);
    }

    /// It is bounded: a room goes first, for it is found without the list, which then says that
    /// not all are named. The longest one there can be is read again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_full_list_drops_rooms_before_threads() {
        let id = |n: usize| format!("{n:04}{}", "\u{1}".repeat(251));
        let thread = |n: usize| (id(n), Some(id(n)));
        let mut list = List::default();
        assert!(list.add(&(id(0), None)));
        for n in 1..MOST {
            assert!(list.add(&thread(n)));
        }
        list.rooms_asked = true;
        assert!(list.add(&thread(MOST)));
        assert!(!list.rooms_asked && !list.places.contains(&(id(0), None)));
        assert!(
            !list.add(&(id(0), None)),
            "threads are not dropped for a room"
        );
        assert!(list.add(&thread(0)));
        assert_eq!(list.places.len(), MOST);
        assert!(!list.places.contains(&thread(1)) && list.places.contains(&thread(2)));

        let client = session().await;
        list.write(client.state_store()).await.expect("saved");
        assert!(
            List::read(client.state_store())
                .await
                .expect("it can be read")
                == list
        );
    }

    /// The running session says where there are drafts: also in rooms that nobody has opened,
    /// which a build that kept no list has stored. It asks them once, bit by bit if there is no
    /// time. A draft that is gone is not named any more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_knows_where_it_has_drafts() {
        let client = session().await;
        let store = client.state_store();
        let fence = AtomicBool::new(false);
        let thread = place(ROOM, Some("$root:localhost"));
        keep(store, &place(OTHER, None), "of an older build").await;
        let listed = Listed::default();
        listed
            .with(store, &thread, keep(store, &thread, "begun"))
            .await;
        // No time to ask the rooms. (A caller that knows of a place gets it all the same.)
        let named = async |also: Vec<Place>| {
            let there = listed.places(&client, also, Instant::now(), &fence).await;
            there.expect("it can be read")
        };
        assert_eq!(named(Vec::new()).await, [thread.clone()]);
        let also = vec![thread.clone(), place(OTHER, None), place("no room", None)];
        assert_eq!(named(also).await, [thread.clone(), place(OTHER, None)]);
        let there = listed.places(&client, Vec::new(), soon(), &fence).await;
        let both = [thread.clone(), place(OTHER, None)];
        assert_eq!(there.expect("it can be read"), both);
        // Another start: both are still known.
        let listed = Listed::default();
        let there = listed
            .places(&client, Vec::new(), Instant::now(), &fence)
            .await;
        assert_eq!(there.expect("it can be read"), both);
        assert!(List::read(store).await.expect("it can be read").rooms_asked);

        keep(store, &thread, "").await;
        let there = listed.places(&client, Vec::new(), soon(), &fence).await;
        assert_eq!(there.expect("it can be read"), both[1..]);
        listed
            .with(store, &thread, keep(store, &thread, "begun again"))
            .await;
        let there = listed.places(&client, Vec::new(), soon(), &fence).await;
        assert_eq!(there.expect("it can be read").len(), 2);
        let again = List::read(store).await.expect("it can be read");
        assert!(again.places.contains(&thread), "it is named in the store");
    }

    /// A room that had to go from a full list is found again, though all rooms were asked before.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_that_a_full_list_dropped_is_asked_again() {
        let client = session().await;
        let store = client.state_store();
        let fence = AtomicBool::new(false);
        keep(store, &place(OTHER, None), "begun").await;
        let listed = Listed::default();
        let named = async || {
            let there = listed.places(&client, Vec::new(), soon(), &fence).await;
            there.expect("it can be read")
        };
        assert_eq!(named().await, [place(OTHER, None)]);
        for n in 0..MOST {
            let thread = place(ROOM, Some(&format!("$root{n}:localhost")));
            let mut known = listed.0.lock().await;
            known.list(store).await.expect("the list").add(&thread);
        }
        let dropped = listed
            .0
            .lock()
            .await
            .list(store)
            .await
            .expect("the list")
            .places();
        assert!(!dropped.contains(&place(OTHER, None)));
        assert_eq!(named().await, [place(OTHER, None)]);
    }

    /// The store of a session that has ended: its list, the places the caller knows of, and all
    /// its rooms, each once.
    #[tokio::test(flavor = "multi_thread")]
    async fn all_drafts_of_a_store_are_found_once() {
        let client = session().await;
        let store = client.state_store();
        let thread = place(ROOM, Some("$root:localhost"));
        let another = place(ROOM, Some("$another:localhost"));
        for (place, text) in [
            (&thread, "listed"),
            (&another, "known to the caller"),
            (&place(ROOM, None), "of a room"),
            (&place(OTHER, None), " "),
        ] {
            keep(store, place, text).await;
        }
        let mut list = List::default();
        list.add(&thread);
        list.add(&place(ROOM, None));
        list.add(&place("no room", None));
        list.rooms_asked = true;
        list.write(store).await.expect("saved");
        let also = vec![another.clone(), thread.clone()];
        let found = all_in(store, also.clone(), Ask::All, soon()).await;
        let found = found.expect("it can be read");
        let places: Vec<Place> = found.into_iter().map(|(place, _)| place).collect();
        assert_eq!(places, [another.clone(), thread.clone(), place(ROOM, None)]);

        // A room that no list names is asked, unless that was done or there is no time.
        keep(store, &place(OTHER, None), "of an older build").await;
        for (ask, until, count) in [
            (Ask::All, soon(), 4),
            (Ask::Once, soon(), 3),
            (Ask::All, Instant::now(), 3),
        ] {
            let found = all_in(store, also.clone(), ask, until).await;
            assert_eq!(found.expect("it can be read").len(), count);
        }
    }
}
