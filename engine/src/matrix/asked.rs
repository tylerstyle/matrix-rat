//! Requests to verify, as the chat they were made in shows them: that somebody asked, and what
//! became of it, as far as the chat itself tells. Their sender puts words into them for apps
//! that know nothing of verifying ("your client does not support …"); those are not shown.
//!
//! The timeline does not wait for the store to say what became of them, and shows it once it
//! is known ([`Looks`]). What anybody in the room sends costs the looks of that room alone.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::{RoomEventCacheUpdate, TimelineVectorDiffs};
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::event_cache::store::EventCacheStoreLockState;
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{EventTimelineItem, TimelineItem};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use crate::model::Message;
use crate::rt;
use crate::time::Instant;

/// What stands in the chat for a request.
pub(super) const ASKED: &str = "Asked to verify";

/// How many requests of a timeline, the newest ones, say what became of them.
const MOST: usize = 50;

/// How long it may take to say it of one: the store, and going through what it gives.
const LOOK: Duration = Duration::from_secs(1);

/// Where one of them took too long, all that are left are looked for again after this pause,
/// this often in a row.
const AGAIN: Duration = Duration::from_secs(5);
const AGAIN_MOST: u32 = 3;

/// What is found is told this often while there is more to look for: each time the whole
/// timeline is sent anew.
const TELL: Duration = Duration::from_millis(250);

/// After so many events that refer to a request, others get their turn. (All of them are
/// looked at: the stores give them in no order, so that behind a limit a third person could
/// hide what counts, and who may say something is seen only then. [`LOOK`] is the limit.)
const STEPS_A_TURN: usize = 500;

/// One line saying what a message is, for the kinds that need no words of ours but this one.
pub(super) fn body(message: &MessageType) -> String {
    if let MessageType::VerificationRequest(_) = message {
        return "asked to verify".to_owned();
    }
    message.body().to_owned()
}

/// What became of a request. That it was completed does not say that somebody is verified:
/// their identity can be another one by now. The person's details say that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Became {
    Completed,
    EmojiDiffered,
    KeysDiffered,
    TimedOut,
    Cancelled,
}

impl Became {
    fn line(self) -> String {
        let words = match self {
            Self::Completed => "completed",
            Self::EmojiDiffered => "⚠ the emoji did not match",
            Self::KeysDiffered => "⚠ the keys did not match",
            Self::TimedOut => "timed out",
            Self::Cancelled => "cancelled",
        };
        format!("{ASKED} · {words}")
    }

    fn warns(self) -> bool {
        matches!(self, Self::EmojiDiffered | Self::KeysDiffered)
    }
}

/// A request in the timeline.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Request {
    id: OwnedEventId,
    asker: OwnedUserId,
    asked: OwnedUserId,
    /// Which time it is that it is among the newest ([`Looks::want`]).
    time: u64,
}

impl Request {
    /// The one `event` is, if it is one.
    fn of(event: &EventTimelineItem) -> Option<Self> {
        let MessageType::VerificationRequest(request) = event.content().as_message()?.msgtype()
        else {
            return None;
        };
        Some(Self {
            id: event.event_id()?.to_owned(),
            asker: event.sender().to_owned(),
            asked: request.to.clone(),
            time: 0,
        })
    }

    /// Whether `user` has a say in it.
    fn is_of(&self, user: &UserId) -> bool {
        user == self.asker || user == self.asked
    }
}

/// `event`, if it can end a verification in a chat.
fn end(event: &Raw<AnySyncTimelineEvent>) -> Option<AnySyncMessageLikeEvent> {
    let kind = event.get_field::<String>("type").ok()??;
    if !matches!(
        kind.as_str(),
        "m.key.verification.done" | "m.key.verification.cancel"
    ) {
        return None;
    }
    match event.deserialize().ok()? {
        AnySyncTimelineEvent::MessageLike(end) => Some(end),
        AnySyncTimelineEvent::State(_) => None,
    }
}

/// What the events that refer to a request say of it.
#[derive(Default)]
struct Told {
    done_by_asker: bool,
    done_by_asked: bool,
    ended: Option<Became>,
}

impl Told {
    /// Takes in one of them. Nobody but the two whom `request` is about has a say in it.
    fn hear(&mut self, step: &Raw<AnySyncTimelineEvent>, request: &Request) {
        let sender = step.get_field::<OwnedUserId>("sender").ok().flatten();
        let Some(sender) = sender.filter(|sender| request.is_of(sender)) else {
            return;
        };
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma CancelCode")]
        match end(step) {
            Some(AnySyncMessageLikeEvent::KeyVerificationDone(SyncMessageLikeEvent::Original(
                _,
            ))) => {
                self.done_by_asker |= sender == request.asker;
                self.done_by_asked |= sender == request.asked;
            }
            Some(AnySyncMessageLikeEvent::KeyVerificationCancel(
                SyncMessageLikeEvent::Original(cancel),
            )) => {
                let why = match &cancel.content.code {
                    CancelCode::MismatchedSas => Became::EmojiDiffered,
                    CancelCode::KeyMismatch
                    | CancelCode::UserMismatch
                    | CancelCode::MismatchedCommitment => Became::KeysDiffered,
                    CancelCode::Timeout => Became::TimedOut,
                    _ => Became::Cancelled,
                };
                // A warning stays, whatever else is said.
                if self.ended.is_none() || why.warns() {
                    self.ended = Some(why);
                }
            }
            _ => {}
        }
    }

    /// What became of `request`: `None` while it is open, and for one that nobody answered.
    fn became(&self, request: &Request) -> Option<Became> {
        let warned = self.ended.is_some_and(Became::warns);
        // Who asks themselves is the only one to say that it is done.
        let two = request.asker != request.asked;
        if two && self.done_by_asker && self.done_by_asked && !warned {
            Some(Became::Completed)
        } else {
            self.ended
        }
    }
}

/// The requests in the timeline of a room, and what is known of them.
#[derive(Default)]
pub(super) struct Requests {
    /// Of the newest [`MOST`] alone.
    known: HashMap<OwnedEventId, Became>,
    /// While there are any.
    looks: Option<Looks>,
}

impl Requests {
    /// Has the requests among `messages`, which `items` were made into, say what became of
    /// them, as far as that is known. The rest is looked for meanwhile ([`Self::found`]).
    pub(super) fn annotate(
        &mut self,
        room: &Room,
        items: &Vector<Arc<TimelineItem>>,
        messages: &mut [Message],
    ) {
        let newest = items.iter().rev().filter_map(|item| item.as_event());
        let requests: Vec<_> = newest.filter_map(Request::of).take(MOST).collect();
        self.say(&requests, messages);
        if requests.is_empty() {
            self.looks = None;
            return;
        }
        match &mut self.looks {
            Some(looks) => looks.want(requests),
            None => self.looks = Some(Looks::start(room.clone(), requests)),
        }
    }

    /// Has the `messages` that are one of `requests` say what is known of it, and keeps what
    /// is known of no other.
    fn say(&mut self, requests: &[Request], messages: &mut [Message]) {
        self.known
            .retain(|id, _| requests.iter().any(|request| request.id == *id));
        for (id, became) in &self.known {
            let message = messages
                .iter_mut()
                .find(|message| message.event_id() == Some(id.as_str()));
            if let Some(message) = message {
                message.body = became.line();
            }
        }
    }

    /// Ready once more is known of them than the last [`Self::annotate`] could say. It may be
    /// dropped before that.
    pub(super) async fn found(&mut self) {
        let Some(looks) = &mut self.looks else {
            return std::future::pending().await;
        };
        while let Some(found) = looks.found.recv().await {
            let mut news = false;
            for (id, became) in found {
                news |= self.known.insert(id, became) != Some(became);
            }
            if news {
                return;
            }
        }
        std::future::pending().await
    }
}

/// Looks for what became of the requests of a room, beside its timeline: with many of them,
/// or a store that is slow, the open room would wait for that long. It ends with this.
struct Looks {
    /// Those to look for.
    requests: watch::Sender<Vec<Request>>,
    /// How often they have changed.
    changes: u64,
    found: UnboundedReceiver<Vec<(OwnedEventId, Became)>>,
    _looking: rt::JoinSet<()>,
}

impl Looks {
    fn start(room: Room, requests: Vec<Request>) -> Self {
        let (requests, wanted) = watch::channel(requests);
        let (tell, found) = unbounded_channel();
        let mut looking = rt::JoinSet::new();
        looking.spawn(look(room, wanted, tell));
        Self {
            requests,
            changes: 0,
            found,
            _looking: looking,
        }
    }

    /// Has it look for `requests` from now on. One that was not among them in between (the
    /// timeline was loaded anew) is another one to it: what was known of it is forgotten, and
    /// is looked for once more.
    fn want(&mut self, mut requests: Vec<Request>) {
        self.changes += 1;
        let time = self.changes;
        self.requests.send_if_modified(|now| {
            for request in &mut requests {
                let before = now.iter().find(|before| before.id == request.id);
                request.time = before.map_or(time, |before| before.time);
            }
            let other = *now != requests;
            *now = requests;
            other
        });
    }
}

/// Looks for each of the `requests` that is new among them, and again for one that an event
/// ends which comes into the room meanwhile. The timeline does not show such an event, so
/// nothing else tells of it; the room's cache does, once it has stored it.
async fn look(
    room: Room,
    mut requests: watch::Receiver<Vec<Request>>,
    tell: UnboundedSender<Vec<(OwnedEventId, Became)>>,
) {
    let Some((cache, _tasks)) = super::cache::room(&room).await else {
        return;
    };
    // Before the first look, so that nothing comes in between unnoticed.
    let Ok((loaded, mut updates)) = cache.subscribe().await else {
        return;
    };
    drop(loaded);
    let client = room.client();
    let mut looked: HashSet<Request> = HashSet::new();
    let mut again = 0;
    loop {
        let wanted = requests.borrow_and_update().clone();
        looked.retain(|request| wanted.contains(request));
        let mut told = Instant::now();
        let mut found = Vec::new();
        let mut missed = false;
        for request in &wanted {
            if looked.contains(request) {
                continue;
            }
            match rt::timeout(LOOK, became(&client, &room, request)).await {
                Ok(Some(became)) => {
                    looked.insert(request.clone());
                    found.extend(became.map(|became| (request.id.clone(), became)));
                }
                Ok(None) | Err(_) => missed = true,
            }
            if !found.is_empty() && told.elapsed() >= TELL {
                told = Instant::now();
                let _ = tell.send(std::mem::take(&mut found));
            }
        }
        if !found.is_empty() {
            let _ = tell.send(found);
        }
        let retry = (missed && again < AGAIN_MOST).then(|| Instant::now() + AGAIN);
        // Until there is something to look for.
        loop {
            tokio::select! {
                changed = requests.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    again = 0;
                    break;
                }
                update = updates.recv() => {
                    let over = match update {
                        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(diffs)) => {
                            ended_by(&diffs, &wanted)
                        }
                        Ok(_) => continue,
                        // Too much came in at once to say what.
                        Err(RecvError::Lagged(_)) => {
                            wanted.iter().map(|request| request.id.clone()).collect()
                        }
                        Err(RecvError::Closed) => return,
                    };
                    if !over.is_empty() {
                        looked.retain(|request| !over.contains(&request.id));
                        again = 0;
                        break;
                    }
                }
                () = async {
                    match retry {
                        Some(at) => rt::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    again += 1;
                    break;
                }
            }
        }
    }
}

/// Those of `requests` that an event in `diffs` ends.
fn ended_by(diffs: &TimelineVectorDiffs, requests: &[Request]) -> Vec<OwnedEventId> {
    let mut over = Vec::new();
    let mut see = |event: &TimelineEvent| {
        let ends = match end(event.raw()) {
            Some(AnySyncMessageLikeEvent::KeyVerificationDone(SyncMessageLikeEvent::Original(
                done,
            ))) => (done.sender, done.content.relates_to.event_id),
            Some(AnySyncMessageLikeEvent::KeyVerificationCancel(
                SyncMessageLikeEvent::Original(cancel),
            )) => (cancel.sender, cancel.content.relates_to.event_id),
            _ => return,
        };
        let (sender, id) = ends;
        if requests
            .iter()
            .any(|request| request.id == id && request.is_of(&sender))
        {
            over.push(id);
        }
    };
    for diff in &diffs.diffs {
        match diff {
            VectorDiff::Append { values } | VectorDiff::Reset { values } => {
                values.iter().for_each(&mut see);
            }
            VectorDiff::PushFront { value }
            | VectorDiff::PushBack { value }
            | VectorDiff::Insert { value, .. }
            | VectorDiff::Set { value, .. } => see(value),
            VectorDiff::Clear
            | VectorDiff::PopFront
            | VectorDiff::PopBack
            | VectorDiff::Remove { .. }
            | VectorDiff::Truncate { .. } => {}
        }
    }
    over
}

/// The room whose store takes its time, for the tests.
#[cfg(test)]
pub(super) const SLOW: &str = "!slow-store:localhost";

/// What became of `request`, as the store has it; `None` if the store does not say.
///
/// Asked for what refers to the request itself, and no further: the cache's own search goes
/// on to what refers to that, event by event, and a third person could make that last.
async fn became(client: &Client, room: &Room, request: &Request) -> Option<Option<Became>> {
    #[cfg(test)]
    if room.room_id() == SLOW {
        rt::sleep(LOOK / 2).await;
    }
    let store = client.event_cache_store().lock().await.ok()?;
    let (EventCacheStoreLockState::Clean(store) | EventCacheStoreLockState::Dirty(store)) = store;
    let steps = store.find_event_relations(
        room.room_id(),
        &request.id,
        Some(&[RelationType::Reference]),
    );
    let steps = steps.await.ok()?;
    // Reading them gives others a turn, who may want the store.
    drop(store);
    Some(told_by(steps.iter().map(|(step, _)| step.raw()), request).await)
}

/// What became of `request` by `steps`, the events that refer to it.
async fn told_by<'a>(
    steps: impl Iterator<Item = &'a Raw<AnySyncTimelineEvent>>,
    request: &Request,
) -> Option<Became> {
    let mut told = Told::default();
    for (n, step) in steps.enumerate() {
        if n % STEPS_A_TURN == STEPS_A_TURN - 1 {
            rt::yield_turn().await;
        }
        told.hear(step, request);
    }
    told.became(request)
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{owned_event_id, owned_user_id, user_id};
    use serde_json::json;

    use super::*;

    type Step = Raw<AnySyncTimelineEvent>;

    fn step(kind: &str, sender: &UserId, code: &str) -> Step {
        let mut content = json!({
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$request" },
        });
        if kind == "cancel" {
            content["code"] = code.into();
            content["reason"] = "words of theirs".into();
        }
        Raw::from_json_string(
            json!({
                "type": format!("m.key.verification.{kind}"), "event_id": "$step",
                "sender": sender, "origin_server_ts": 1_000, "content": content,
            })
            .to_string(),
        )
        .unwrap()
    }

    fn request(asker: OwnedUserId, asked: OwnedUserId) -> Request {
        Request {
            id: owned_event_id!("$request"),
            asker,
            asked,
            time: 0,
        }
    }

    /// Only the two whom it is about have a say, a verification is completed once both of them
    /// say so, and a warning is never lost.
    #[tokio::test]
    async fn what_became_of_a_request_is_what_the_two_of_them_say() {
        let (ann, bob, eve) = (
            user_id!("@ann:example.org"),
            user_id!("@bob:example.org"),
            user_id!("@eve:example.org"),
        );
        let request = request(ann.to_owned(), bob.to_owned());
        let done = |who: &UserId| step("done", who, "");
        let cancel = |who: &UserId, code: &str| step("cancel", who, code);
        for (steps, became) in [
            (vec![], None),
            (vec![done(ann)], None),
            (vec![done(ann), done(ann), done(eve)], None),
            (vec![done(ann), done(bob)], Some(Became::Completed)),
            (vec![cancel(eve, "m.user")], None),
            (vec![cancel(bob, "m.user")], Some(Became::Cancelled)),
            (
                vec![cancel(bob, "org.example.why")],
                Some(Became::Cancelled),
            ),
            (vec![cancel(ann, "m.timeout")], Some(Became::TimedOut)),
            (
                vec![done(ann), cancel(bob, "m.user")],
                Some(Became::Cancelled),
            ),
            (
                vec![cancel(ann, "m.user"), cancel(bob, "m.mismatched_sas")],
                Some(Became::EmojiDiffered),
            ),
            (
                vec![cancel(bob, "m.key_mismatch"), done(ann), done(bob)],
                Some(Became::KeysDiffered),
            ),
        ] {
            let told = told_by(steps.iter(), &request).await;
            assert_eq!(told, became, "{steps:?}");
        }
        assert_eq!(Became::Completed.line(), "Asked to verify · completed");
        assert!(Became::EmojiDiffered.line().contains("⚠"));
    }

    /// Whatever a third person sends that refers to the request, and wherever the store has
    /// the one step that counts among it.
    #[tokio::test]
    async fn a_third_person_cannot_hide_a_warning_behind_what_they_send() {
        let (ann, bob) = (user_id!("@ann:example.org"), user_id!("@bob:example.org"));
        let request = request(ann.to_owned(), bob.to_owned());
        let theirs = step("done", user_id!("@eve:example.org"), "");
        for at in [0, 2_500, 5_000] {
            let mut steps = vec![theirs.clone(); 5_000];
            steps.insert(at, step("cancel", bob, "m.mismatched_sas"));
            let became = told_by(steps.iter(), &request).await;
            assert_eq!(became, Some(Became::EmojiDiffered), "at {at}");
        }
    }

    /// However many requests go through a room while it is open, only those that can say
    /// something are remembered.
    #[test]
    fn nothing_is_kept_of_a_request_that_is_no_longer_among_the_newest() {
        let ann = owned_user_id!("@ann:example.org");
        let all: Vec<_> = (0..500)
            .map(|n| Request {
                id: matrix_sdk::ruma::EventId::parse(format!("$request{n}")).unwrap(),
                ..request(ann.clone(), ann.clone())
            })
            .collect();
        let mut requests = Requests::default();
        for newest in all.windows(MOST) {
            for request in newest {
                requests.known.insert(request.id.clone(), Became::Cancelled);
            }
            requests.say(newest, &mut []);
            assert_eq!(requests.known.len(), MOST);
        }
        requests.say(&[], &mut []);
        assert!(requests.known.is_empty());
    }

    /// The timeline of a room may be loaded anew, with a request gone from it for a moment:
    /// what became of it is not lost with that, a warning least of all.
    #[test]
    fn a_request_that_was_gone_in_between_is_looked_for_again() {
        let ann = owned_user_id!("@ann:example.org");
        let stays = request(ann.clone(), ann.clone());
        let goes = Request {
            id: owned_event_id!("$goes"),
            ..stays.clone()
        };
        let both = vec![stays.clone(), goes.clone()];
        let (requests, mut wanted) = watch::channel(both.clone());
        let mut looks = Looks {
            requests,
            changes: 0,
            found: unbounded_channel().1,
            _looking: rt::JoinSet::new(),
        };
        looks.want(both.clone());
        assert!(!wanted.has_changed().unwrap());
        // It does not see each change, only what is wanted when it is through.
        looks.want(vec![stays.clone()]);
        looks.want(both);
        let now = wanted.borrow_and_update().clone();
        assert!(now[0] == stays, "looked for again without need");
        assert!(now[1].id == goes.id && now[1] != goes, "taken for known");
    }

    /// One and the same person cannot be the two who say that it is done.
    #[tokio::test]
    async fn who_asks_themselves_never_completes_it() {
        let eve = owned_user_id!("@eve:example.org");
        let request = request(eve.clone(), eve.clone());
        let done = step("done", &eve, "");
        let twice = [done.clone(), done.clone()];
        assert_eq!(told_by(twice.iter(), &request).await, None);
        let warned = step("cancel", &eve, "m.mismatched_sas");
        let became = told_by([warned, done].iter(), &request).await;
        assert_eq!(became, Some(Became::EmojiDiffered));
    }
}
