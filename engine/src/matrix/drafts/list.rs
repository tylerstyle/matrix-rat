//! Which rooms and threads of an account have a draft here. The store knows a draft only by a
//! hash of its room and thread: who names the place gets it, but nobody can ask which places
//! there are. All rooms can be asked one after the other; the threads cannot, as nothing says
//! which there are. So the places are written down in the same store, each before its first
//! draft is.
//!
//! A place whose draft is gone goes, too, once it is: else a thousand threads that were written in
//! at one time or another would push out those that have a draft now. So the list may name a
//! place without a draft, never the other way round, but for the drafts of a build that kept no
//! list: those of rooms are found by asking ([`Listed::places`],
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
    /// A place had to make room for another. (Of the running session: where all rooms are being
    /// asked, that was for nothing.)
    #[serde(skip)]
    made_room: bool,
}

impl List {
    /// The one in the store. One that this build cannot read is none: the rooms are asked again.
    pub(in crate::matrix) async fn read(store: &DynStateStore) -> Result<Self> {
        #[cfg(test)]
        super::testing::asked(store, "read", "list").await?;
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
        #[cfg(test)]
        super::testing::asked(store, "write", "list").await?;
        store.set_custom_value_no_read(LIST, bytes).await?;
        Ok(())
    }

    /// Names `place`. Whether that changes the list.
    pub(in crate::matrix) fn add(&mut self, place: &Place) -> bool {
        if self.names(place) {
            return false;
        }
        if self.places.len() >= MOST {
            let room = self.places.iter().position(|(_, thread)| thread.is_none());
            // (What is not named any more is to be asked for.)
            let said_all = std::mem::take(&mut self.rooms_asked);
            self.made_room = true;
            match room {
                Some(room) => drop(self.places.remove(room)),
                None if place.1.is_none() => return said_all,
                None => drop(self.places.remove(0)),
            }
        }
        self.places.push(place.clone());
        true
    }

    /// The draft of `place` is gone. Whether that changes the list.
    pub(in crate::matrix) fn remove(&mut self, place: &Place) -> bool {
        let before = self.places.len();
        self.places.retain(|named| named != place);
        self.places.len() < before
    }

    pub(in crate::matrix) fn names(&self, place: &Place) -> bool {
        self.places.contains(place)
    }

    pub(in crate::matrix) fn len(&self) -> usize {
        self.places.len()
    }

    #[cfg(test)]
    pub(in crate::matrix) fn says_all_rooms_were_asked(&mut self) {
        self.rooms_asked = true;
    }

    #[cfg(test)]
    pub(in crate::matrix) fn places(&self) -> Vec<Place> {
        self.places.clone()
    }
}

/// The list of the running session's store, for those who store drafts and those who look for
/// them.
#[derive(Clone, Default)]
pub struct Listed {
    known: Arc<Mutex<Known>>,
    /// Another page has the session: whoever still looks for drafts writes nothing any more.
    fence: Arc<AtomicBool>,
}

#[derive(Default)]
struct Known {
    /// As it is in the store. None until it is read.
    list: Option<List>,
    /// Where not all rooms were asked yet for a draft that no list names.
    asking: Option<Asking>,
}

/// The rooms are asked bit by bit, and go on the list together in the end.
#[derive(Default)]
struct Asking {
    /// Those still to be asked.
    left: Vec<OwnedRoomId>,
    /// Those of the others that have a draft.
    found: Vec<Place>,
}

impl Known {
    async fn list(&mut self, store: &DynStateStore) -> Result<&mut List> {
        if self.list.is_none() {
            self.list = Some(List::read(store).await?);
        }
        self.list.as_mut().ok_or_else(|| anyhow!("no list"))
    }

    /// Does `change` to the list, and has the store keep it if that says that there is something
    /// new. The only way to change it: if it cannot be written all is as before, here as in the
    /// store, so that whoever comes next tries again.
    async fn change(
        &mut self,
        store: &DynStateStore,
        change: impl FnOnce(&mut List) -> bool,
    ) -> Result<()> {
        let list = self.list(store).await?;
        let before = list.clone();
        if !change(list) {
            return Ok(());
        }
        let written = list.write(store).await;
        if written.is_err() {
            *list = before;
        }
        written
    }

    /// Has the store name `place`.
    async fn name(&mut self, store: &DynStateStore, place: &Place) -> Result<()> {
        self.change(store, |list| list.add(place)).await
    }

    /// Has the store name none of the places of which `gone` is true.
    async fn forget(&mut self, store: &DynStateStore, gone: impl Fn(&Place) -> bool) -> Result<()> {
        let forget = |list: &mut List| {
            let before = list.places.len();
            list.places.retain(|place| !gone(place));
            list.places.len() < before
        };
        self.change(store, forget).await
    }
}

impl Listed {
    pub fn set_write_fence(&mut self, fence: Arc<AtomicBool>) {
        self.fence = fence;
    }

    fn fenced(&self) -> bool {
        waited::fenced(&self.fence)
    }

    /// Does `save`, which stores a draft for `place`, once the list names that. Nobody takes it
    /// off the list meanwhile. (A list that cannot be written keeps no draft out of the store.)
    pub async fn with<T>(
        &self,
        store: &DynStateStore,
        place: &Place,
        save: impl Future<Output = T>,
    ) -> T {
        let mut known = self.known.lock().await;
        if let Err(err) = known.name(store, place).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not list a draft");
        }
        save.await
    }

    /// Does `save`, which takes the draft of `place` out of the store, and then takes that off the
    /// list. (Still there it does no harm: nothing is found there.)
    pub async fn without<T, E>(
        &self,
        store: &DynStateStore,
        place: &Place,
        save: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let mut known = self.known.lock().await;
        let saved = save.await?;
        if let Err(err) = known.forget(store, |named| named == place).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not take a draft off the list");
        }
        Ok(saved)
    }

    /// Does `remove`, which takes the drafts of a room out of the store, those of these threads
    /// too, and then takes them all off the list.
    pub async fn without_room<F: Future<Output = Result<()>>>(
        &self,
        store: &DynStateStore,
        room_id: &str,
        remove: impl FnOnce(Vec<String>) -> F,
    ) -> Result<()> {
        let mut known = self.known.lock().await;
        let list = known.list(store).await.map(|list| &*list.places);
        let its = list.unwrap_or_default().iter();
        let its = its.filter(|(room, _)| room == room_id);
        let threads = its.filter_map(|(_, thread)| thread.clone()).collect();
        remove(threads).await?;
        if let Err(err) = known.forget(store, |(room, _)| room == room_id).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not take a room's drafts off the list");
        }
        Ok(())
    }

    /// Names a place where a draft was found, if there still is one.
    pub async fn found(&self, store: &DynStateStore, place: &Place) {
        let mut known = self.known.lock().await;
        let named = async {
            let there = !read_in(store, place).await?.trim().is_empty();
            match there && !self.fenced() {
                true => known.name(store, place).await,
                false => Ok(()),
            }
        };
        if let Err(err) = named.await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not list a draft");
        }
    }

    /// The rooms and threads that have a draft: of those on the list, of `also`, and of all
    /// rooms, which are asked the first time ever, for older builds kept no list. That goes
    /// on until `until`, and a later call goes on where this one ended.
    pub(in crate::matrix) async fn places(
        &self,
        client: &Client,
        also: Vec<Place>,
        until: Instant,
    ) -> Result<There> {
        let store = client.state_store();
        let mut known = self.known.lock().await;
        let mut named = known.list(store).await?.places.clone();
        // (Those that the calls before this one have found.)
        named.extend(known.asking.iter().flat_map(|asking| asking.found.clone()));
        drop(known);
        named.extend(also);
        let mut looked = Looked::default();
        self.look_at(store, named, &mut looked).await?;
        loop {
            let mut known = self.known.lock().await;
            let list = known.list(store).await?;
            if list.rooms_asked {
                // (Another call may have found out about the last of them while this one was
                // looking.)
                let more = looked.lacks(&list.places);
                if more.is_empty() {
                    return Ok(looked.there(true));
                }
                drop(known);
                self.look_at(store, more, &mut looked).await?;
                continue;
            }
            if Instant::now() >= until {
                return Ok(looked.there(false));
            }
            if known.asking.is_none() {
                known.list(store).await?.made_room = false;
            }
            let asking = known.asking.get_or_insert_with(|| {
                let rooms = client.rooms().into_iter();
                let rooms = rooms.filter(|room| may_have_one(room.state()));
                let left = rooms.map(|room| room.room_id().to_owned()).collect();
                let found = Vec::new();
                Asking { left, found }
            });
            let Some(room) = asking.left.last() else {
                let found = std::mem::take(&mut asking.found);
                known.asking = None;
                let all = self.all_were_asked(&mut known, store, &found).await;
                drop(known);
                // (Of the rooms that another call has asked.)
                let more = looked.lacks(&found);
                self.look_at(store, more, &mut looked).await?;
                return Ok(looked.there(all));
            };
            let place = (room.to_string(), None);
            let has_one = !read_in(store, &place).await?.trim().is_empty();
            asking.left.pop();
            if has_one {
                asking.found.push(place.clone());
                if looked.at.insert(place.clone()) {
                    looked.places.push(place);
                }
            }
        }
    }

    /// The same of `rooms` alone. Each of them is asked, whether all were before or not.
    pub(in crate::matrix) async fn places_in(
        &self,
        store: &DynStateStore,
        rooms: &[OwnedRoomId],
        also: Vec<Place>,
    ) -> Result<There> {
        let mut named = self.known.lock().await.list(store).await?.places.clone();
        named.extend(also);
        named.retain(|(room, _)| rooms.iter().any(|this| this == room));
        named.extend(rooms.iter().map(|room| (room.to_string(), None)));
        let mut looked = Looked::default();
        self.look_at(store, named, &mut looked).await?;
        Ok(looked.there(true))
    }

    /// Which of `named` have a draft, but for those it has `looked` at before. The others need not
    /// be on the list.
    async fn look_at(
        &self,
        store: &DynStateStore,
        named: Vec<Place>,
        looked: &mut Looked,
    ) -> Result<()> {
        for place in named {
            if !looked.at.insert(place.clone()) {
                continue;
            }
            // (Held for one place at a time: a draft may be waiting to be stored.)
            let mut known = self.known.lock().await;
            // (No build writes ids into a list that are none.)
            let is_one = super::ids(&place).is_ok();
            if is_one && !read_in(store, &place).await?.trim().is_empty() {
                looked.places.push(place);
            } else if !self.fenced()
                && let Err(err) = known.forget(store, |named| *named == place).await
            {
                // (Nothing is found there the next time either.)
                tracing::warn!(why = %logsafe::kind_any(&err), "could not take a draft off the list");
            }
        }
        Ok(())
    }

    /// Every room was asked, and these have a draft: they go on the list. Whether these and all
    /// others that it names are all there are.
    async fn all_were_asked(
        &self,
        known: &mut Known,
        store: &DynStateStore,
        found: &[Place],
    ) -> bool {
        // (Nothing is written down any more, and the next call would have to ask again.)
        if self.fenced() {
            return false;
        }
        let mut all = true;
        let ends = |list: &mut List| {
            let mut more = false;
            for place in found {
                more |= list.add(place);
            }
            // One that was asked may have left the list meanwhile, or now: the next call begins
            // anew.
            all = !list.made_room;
            std::mem::replace(&mut list.rooms_asked, all) != all || more
        };
        if let Err(err) = known.change(store, ends).await {
            // (So does it then.)
            tracing::warn!(why = %logsafe::kind_any(&err), "could not list the drafts of the rooms");
        }
        all
    }
}

/// Where there are drafts.
pub(in crate::matrix) struct There {
    pub places: Vec<Place>,
    /// Else there was no time to ask every room, and there may be more.
    pub all: bool,
}

/// How far one call of [`Listed::places`] has come.
#[derive(Default)]
struct Looked {
    at: HashSet<Place>,
    /// Those of them that have a draft.
    places: Vec<Place>,
}

impl Looked {
    /// Those of `places` that it has not looked at.
    fn lacks(&self, places: &[Place]) -> Vec<Place> {
        let more = places.iter().filter(|place| !self.at.contains(*place));
        more.cloned().collect()
    }

    fn there(self, all: bool) -> There {
        let places = self.places;
        There { places, all }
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
pub(in crate::matrix) enum Ask<'a> {
    /// All, whatever the list says: an older build may have had the store since.
    All,
    /// All, unless that was done once.
    Once,
    /// The time was up after this one, by the order of their ids (or before the first, if it is
    /// empty): only the others, and no other places.
    After(&'a str),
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

/// The drafts in the store of a session that has ended.
pub(in crate::matrix) struct All {
    pub drafts: Vec<(Place, String)>,
    /// There was no time to ask the rooms after this one ([`Ask::After`]).
    pub asked_to: Option<String>,
}

/// The drafts in the store of a session that has ended, each with its place: those of the list
/// first, of which the app may have let go ([`waited::comes_back`]), then those of `also`, and then
/// those of the rooms, as far as they can be asked until `until`.
pub(in crate::matrix) async fn all_in(
    store: &DynStateStore,
    also: Vec<Place>,
    ask: Ask<'_>,
    until: Instant,
) -> Result<All> {
    let list = List::read(store).await?;
    let mut named = list.places;
    named.extend(also);
    let mut seen = HashSet::new();
    named.retain(|place| seen.insert(place.clone()));
    let (mut drafts, mut last) = match ask {
        Ask::After(room) => (Vec::new(), room.to_owned()),
        Ask::All | Ask::Once => (those_of(store, named).await?, String::new()),
    };
    if list.rooms_asked && ask == Ask::Once {
        let asked_to = None;
        return Ok(All { drafts, asked_to });
    }
    let left = until.saturating_duration_since(Instant::now());
    let all = RoomLoadSettings::All;
    let Ok(rooms) = crate::rt::timeout(left, store.get_room_infos(&all)).await else {
        tracing::warn!(why = %logsafe::TIMED_OUT, "could not ask the rooms for their drafts");
        let asked_to = Some(last);
        return Ok(All { drafts, asked_to });
    };
    let rooms = rooms?.into_iter();
    let rooms = rooms.filter(|room| may_have_one(room.state()));
    let mut rooms: Vec<String> = rooms.map(|room| room.room_id().to_string()).collect();
    rooms.retain(|room| *room > last);
    rooms.sort_unstable();
    for room in rooms {
        let place = (room, None);
        if seen.contains(&place) {
            continue;
        }
        // (Or there are more than can come back at once.)
        if Instant::now() >= until || drafts.len() >= MOST {
            tracing::warn!(why = %logsafe::TIMED_OUT, "could not ask all rooms for their drafts");
            let asked_to = Some(last);
            return Ok(All { drafts, asked_to });
        }
        last.clone_from(&place.0);
        drafts.extend(those_of(store, vec![place]).await?);
    }
    let asked_to = None;
    Ok(All { drafts, asked_to })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::matrix::drafts::{testing, write_in};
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
        list.rooms_asked = true;
        let news = list.add(&(id(0), None));
        assert!(news && !list.rooms_asked, "one is not named");
        assert!(
            !list.add(&(id(0), None)),
            "threads are not dropped for a room"
        );
        assert!(list.add(&thread(0)));
        assert_eq!(list.places.len(), MOST);
        assert!(!list.places.contains(&thread(1)) && list.places.contains(&thread(2)));

        let client = session().await;
        list.write(client.state_store()).await.expect("saved");
        let read = List::read(client.state_store()).await;
        assert!(read.expect("it can be read").places == list.places);
    }

    /// What `listed` finds where there is time to ask all the rooms, or none.
    async fn named(
        listed: &Listed,
        client: &Client,
        also: Vec<Place>,
        time: bool,
    ) -> (Vec<Place>, bool) {
        let until = if time { soon() } else { Instant::now() };
        let there = listed.places(client, also, until).await;
        let There { places, all } = there.expect("it can be read");
        (places, all)
    }

    async fn stored(client: &Client) -> List {
        let list = List::read(client.state_store()).await;
        list.expect("it can be read")
    }

    /// The running session says where there are drafts: also in rooms that nobody has opened,
    /// which a build that kept no list has stored. It asks them once, bit by bit if there is no
    /// time, and says so until it has.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_knows_where_it_has_drafts() {
        let client = session().await;
        let store = client.state_store();
        let (thread, other) = (place(ROOM, Some("$root:localhost")), place(OTHER, None));
        keep(store, &other, "of an older build").await;
        let listed = Listed::default();
        listed
            .with(store, &thread, keep(store, &thread, "begun"))
            .await;
        let none = Vec::new;
        // (A caller that knows of a place gets it all the same.)
        let there = named(&listed, &client, none(), false).await;
        assert_eq!(there, (vec![thread.clone()], false));
        let also = vec![thread.clone(), other.clone(), place("no room", None)];
        let both = vec![thread.clone(), other.clone()];
        let there = named(&listed, &client, also, false).await;
        assert_eq!(there, (both.clone(), false));
        let there = named(&listed, &client, none(), true).await;
        assert_eq!(there, (both.clone(), true));
        // Another start: both are still known.
        let listed = Listed::default();
        let there = named(&listed, &client, none(), false).await;
        assert_eq!(there, (both, true));
        assert!(stored(&client).await.rooms_asked);
    }

    /// Two may look at the same time, for each question about a logout looks anew. They ask the
    /// rooms together, so one may hear that all were asked while it is still at something else, or
    /// before it knows what the other has found: it says that these are all only once it has them.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_that_look_at_once_both_find_all_drafts() {
        let thread = |n: usize| place(ROOM, Some(&format!("$none{n}:localhost")));
        for busy in [0, 1, 20] {
            let client = session().await;
            let store = client.state_store();
            let both = HashSet::from([place(ROOM, None), place(OTHER, None)]);
            for place in &both {
                keep(store, place, "of an older build").await;
            }
            let listed = Listed::default();
            // (They wait in line for it, so that from here on it is always the other's turn.)
            let line = listed.known.lock().await;
            let also = (0..busy).map(thread).collect();
            let one = named(&listed, &client, also, true);
            let other = named(&listed, &client, Vec::new(), true);
            let begin = async { drop(line) };
            let (one, other, ()) = tokio::join!(one, other, begin);
            for (places, all) in [one, other] {
                assert!(all, "{busy}");
                assert_eq!(places.len(), both.len(), "{busy}");
                assert_eq!(HashSet::from_iter(places), both, "{busy}");
            }
        }
    }

    /// A place whose draft is gone goes from the list, in the store too: else those of long ago
    /// would push out the threads that have one now. So does all of a room that is forgotten.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_without_a_draft_leaves_the_list() {
        let client = session().await;
        let store = client.state_store();
        let listed = Listed::default();
        let thread = |n: usize| place(ROOM, Some(&format!("$root{n}:localhost")));
        let other = place(OTHER, Some("$root0:localhost"));
        for place in [&thread(0), &thread(1), &thread(2), &other] {
            listed.with(store, place, keep(store, place, "begun")).await;
        }
        let sent = async {
            keep(store, &thread(0), "").await;
            anyhow::Ok(())
        };
        listed
            .without(store, &thread(0), sent)
            .await
            .expect("saved");
        assert_eq!(
            stored(&client).await.places,
            [thread(1), thread(2), other.clone()]
        );
        // Its draft went without the list (an older build has sent it, say).
        keep(store, &thread(1), " ").await;
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there.0, [thread(2), other.clone()]);
        assert_eq!(stored(&client).await.places, [thread(2), other.clone()]);
        // One that could not be taken out stays.
        let refused = async { Err::<(), _>(anyhow!("busy")) };
        assert!(listed.without(store, &thread(2), refused).await.is_err());
        assert_eq!(stored(&client).await.places, [thread(2), other.clone()]);

        crate::matrix::drafts::forget(&client, &listed, ROOM, &[])
            .await
            .expect("removed");
        assert_eq!(stored(&client).await.places, [other]);
        assert_eq!(
            read_in(store, &thread(2)).await.expect("it can be read"),
            ""
        );
    }

    /// A draft that is told to the app is listed if it is still there, and only by the page that
    /// has the session.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_was_found_is_listed_while_it_is_there() {
        let client = session().await;
        let store = client.state_store();
        let mut listed = Listed::default();
        let (thread, sent) = (
            place(ROOM, Some("$a:localhost")),
            place(ROOM, Some("$b:localhost")),
        );
        keep(store, &thread, "of an older build").await;
        listed.found(store, &sent).await;
        listed.found(store, &thread).await;
        assert_eq!(stored(&client).await.places, std::slice::from_ref(&thread));

        let another_page = Arc::new(AtomicBool::new(true));
        listed.set_write_fence(another_page);
        keep(store, &sent, "of the other page").await;
        listed.found(store, &sent).await;
        keep(store, &thread, "").await;
        let there = named(&listed, &client, vec![sent.clone()], true).await;
        // (Nothing says for later that all rooms were asked, so it does not either.)
        assert_eq!(there, (vec![sent], false));
        assert_eq!(stored(&client).await.places, [thread]);
        assert!(!stored(&client).await.rooms_asked);
    }

    /// A room that had to go from a full list is found again, though all rooms were asked before
    /// or are just being asked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_that_a_full_list_dropped_is_asked_again() {
        let client = session().await;
        let store = client.state_store();
        let other = place(OTHER, None);
        let listed = Listed::default();
        listed
            .with(store, &other, keep(store, &other, "begun"))
            .await;
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![other.clone()], true));
        for n in 0..MOST {
            let thread = place(ROOM, Some(&format!("$root{n}:localhost")));
            let mut known = listed.known.lock().await;
            known.list(store).await.expect("the list").add(&thread);
        }
        let full = async || {
            let mut known = listed.known.lock().await;
            known.list(store).await.expect("the list").clone()
        };
        assert!(!full().await.names(&other));
        // (The threads have none any more, so there is room for it again.)
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![other.clone()], true));

        // While they are being asked: that has to begin anew.
        {
            let mut known = listed.known.lock().await;
            known.asking = Some(Asking::default());
            let list = known.list(store).await.expect("the list");
            list.rooms_asked = false;
            list.made_room = true;
            list.remove(&other);
        }
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (Vec::new(), false));
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![other], true));
    }

    /// Where the list cannot be written, what is known of it here is what the store has: whoever
    /// comes next tries again, and nobody goes by something that the next start does not know.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_that_cannot_be_written_stays_as_it_was() {
        let client = session().await;
        let store = client.state_store();
        let (thread, other) = (place(ROOM, Some("$root:localhost")), place(OTHER, None));
        let listed = Listed::default();
        listed
            .with(store, &thread, keep(store, &thread, "begun"))
            .await;
        keep(store, &other, "of an older build").await;
        let known = async || {
            let mut known = listed.known.lock().await;
            known.list(store).await.expect("the list").clone()
        };
        let before = stored(&client).await;
        assert!(known().await == before && !before.rooms_asked);
        testing::refuse(store, &[("write", "list")]).await;

        // All rooms were asked, and what was found is said. It is not known for the next time.
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![thread.clone(), other.clone()], true));
        assert!(known().await == before);
        // Sent, and the place is still named.
        let sent = async {
            keep(store, &thread, "").await;
            anyhow::Ok(())
        };
        listed.without(store, &thread, sent).await.expect("saved");
        assert!(known().await == before);
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![other.clone()], true));
        assert!(known().await == before && stored(&client).await == before);

        testing::refuse(store, &[]).await;
        let there = named(&listed, &client, Vec::new(), true).await;
        assert_eq!(there, (vec![other.clone()], true));
        let now = stored(&client).await;
        assert!(known().await == now && now.rooms_asked);
        assert_eq!(now.places, [other]);
    }

    /// With more drafts than the list names not every room is on it: each look asks them all, and
    /// those that found their place on it stay there.
    #[tokio::test(flavor = "multi_thread")]
    async fn rooms_that_were_found_are_listed_though_not_all_have_a_place() {
        let client = session().await;
        let store = client.state_store();
        let both = [place(ROOM, None), place(OTHER, None)];
        for place in &both {
            keep(store, place, "begun").await;
        }
        let mut list = List::default();
        for n in 1..MOST {
            let thread = place(ROOM, Some(&format!("$root{n}:localhost")));
            keep(store, &thread, "begun").await;
            list.add(&thread);
        }
        list.write(store).await.expect("saved");
        let there = named(&Listed::default(), &client, Vec::new(), true).await;
        assert_eq!((there.0.len(), there.1), (MOST + 1, false));
        let listed = stored(&client).await;
        assert_eq!(listed.places.len(), MOST);
        assert_eq!(both.iter().filter(|room| listed.names(room)).count(), 1);
        assert!(!listed.rooms_asked);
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
        let all = async |ask, until| {
            let found = all_in(store, also.clone(), ask, until).await;
            let All { drafts, asked_to } = found.expect("it can be read");
            let places: Vec<Place> = drafts.into_iter().map(|(place, _)| place).collect();
            (places, asked_to)
        };
        let three = vec![thread.clone(), place(ROOM, None), another.clone()];
        assert_eq!(all(Ask::All, soon()).await, (three.clone(), None));

        // A room that no list names is asked, unless that was done or there is no time. Then the
        // others can be asked the next time, and nothing else with them.
        keep(store, &place(OTHER, None), "of an older build").await;
        let (places, asked_to) = all(Ask::All, soon()).await;
        assert_eq!((places.len(), asked_to), (4, None));
        assert_eq!(all(Ask::Once, soon()).await, (three.clone(), None));
        let start = Some(String::new());
        assert_eq!(all(Ask::All, Instant::now()).await, (three, start.clone()));
        let after = all(Ask::After(""), Instant::now()).await;
        assert_eq!(after, (Vec::new(), start));
        let after = all(Ask::After(ROOM), soon()).await;
        assert_eq!(after, (vec![place(OTHER, None)], None));
        let after = all(Ask::After(OTHER), soon()).await;
        assert_eq!(after, (Vec::new(), None));
    }
}
