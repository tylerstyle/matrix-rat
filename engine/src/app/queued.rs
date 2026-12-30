//! Whether something still waits to be sent, and how many drafts there are, for the questions
//! before a logout, which deletes the send queue and the drafts with the rest, and before a room is
//! left, which deletes those of that room ([`leaving`]). The app sees the open room, and has what
//! waits in the message boxes; what waits in the other rooms, also since before the start, the
//! worker has to say. How the questions put it: [`words`].

use std::collections::HashSet;
use std::time::Duration;

use super::App;
use super::attach::Scope;
use super::question::About;
use crate::manage::Confirm;
use crate::matrix::{MatrixCmd, Queued};
use crate::model::{Message, Room, SendState};
use crate::time::Instant;

mod leaving;
mod on_their_way;
mod words;
pub(super) use words::so_many;

use on_their_way::Over;
use words::Waits;

/// While the question stands it is asked again this long after the last time: what waited may be
/// sent meanwhile.
const AGAIN: Duration = Duration::from_secs(1);
/// And so long after one that got no answer: a worker that starts its session anew gives none.
const UNANSWERED: Duration = Duration::from_secs(5);

/// The rooms whose messages and drafts a question is about.
enum Rooms {
    /// All: a logout.
    All,
    /// Those that are left together, first the one that the user leaves.
    These(Vec<String>),
}

impl Rooms {
    fn has(&self, room_id: &str) -> bool {
        match self {
            Self::All => true,
            Self::These(rooms) => rooms.iter().any(|room| room == room_id),
        }
    }

    /// The room that the worker is asked about. It finds the others itself.
    fn asked(&self) -> Option<String> {
        match self {
            Self::All => None,
            Self::These(rooms) => rooms.first().cloned(),
        }
    }
}

/// What the worker said last, and what it was asked since.
#[derive(Default, PartialEq)]
pub(crate) struct Seen {
    /// The room it was asked about, which is to be left; else it is all rooms.
    room: Option<String>,
    said: Queued,
    /// The rooms and threads that have a draft in the store.
    drafts: HashSet<Scope>,
    /// Where something is in the send queue that it may not have seen there.
    over: Over,
    /// The account whose session waits for a login again.
    ended: Option<String>,
    /// Not answered yet.
    request: Option<u64>,
    asked_at: Option<Instant>,
}

/// Hand-written: neither which room it is about, nor where there are drafts or how many.
impl std::fmt::Debug for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seen")
            .field("of_one_room", &self.room.is_some())
            .field("said", &self.said)
            .field("asked", &self.request.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl Seen {
    pub(crate) fn is_answered(&self) -> bool {
        self.said != Queued::Unknown
    }
}

#[cfg(test)]
impl App {
    /// The number that the worker was asked with last, until it has answered.
    pub(crate) fn queued_request(&self) -> Option<u64> {
        self.queued.request
    }

    /// All that the question before a logout is made of, for a test that finds it wrong.
    pub(crate) fn unsent_in_parts(&self) -> String {
        let said = match self.queued.said {
            Queued::Unknown => "nobody knows".to_owned(),
            Queued::Nothing => "nothing".to_owned(),
            Queued::Something(n) => format!("something, {n} messages"),
        };
        let states = |room: &Room| {
            let states = room.messages.iter().map(|one| one.state);
            states.filter(|state| *state != SendState::Sent).count()
        };
        let rooms: Vec<usize> = self.rooms.iter().map(states).collect();
        format!(
            "{:?}\n  the worker says: {said}, drafts in {:?}, asked again: {}\n  the app has: \
             drafts {:?}, sends out: {} (files or texts handed over: {}, texts: {}), changes: {}, \
             not sent in each room: {rooms:?}, open: {:?}",
            self.logout_losses(),
            self.queued.drafts,
            self.queued.request.is_some(),
            self.drafts_here(self.whose_login_ended()),
            self.sends_out(),
            self.attach.sends_out(),
            self.drafts.texts_out(),
            self.edits.any(),
            self.open_room_id(),
        )
    }
}

impl Seen {
    /// The worker has stopped, and with it the answer: the question at Log out asks the next one
    /// at once.
    pub(super) fn stop_waiting(&mut self) {
        self.request = None;
        self.asked_at = None;
    }

    /// Itself, if it is about `rooms`. What was said of others does not count for them.
    fn of(&self, rooms: &Rooms) -> Option<&Self> {
        (self.room == rooms.asked()).then_some(self)
    }

    /// Something of the room `room_id`, of which the app has kept count, is in the send queue now.
    pub(super) fn went_over(&mut self, room_id: &str) {
        self.over.goes(room_id);
    }

    /// The worker has written that draft, or its deletion, since it said where there are any.
    pub(super) fn draft_is_kept(&mut self, scope: Scope, is_one: bool) {
        match is_one {
            true => self.drafts.insert(scope),
            false => self.drafts.remove(&scope),
        };
    }
}

impl App {
    /// As the settings open, or Room info of `room`. What was said when they were open last may be
    /// long ago, and something may wait since: until the answer is there, nobody knows.
    pub(super) fn ask_queued_anew(&mut self, room: Option<String>) {
        self.queued.room = room;
        self.queued.said = Queued::Unknown;
        self.queued.drafts.clear();
        self.queued.over.forget();
        self.queued.request = None;
        self.ask_queued();
    }

    /// While they are open nothing new is written. Until the answer is there, the one before
    /// it holds.
    pub(super) fn ask_queued(&mut self) {
        if self.is_demo() || !self.worker_live() {
            return;
        }
        let request = self.devices.next_request + 1;
        self.devices.next_request = request;
        self.queued.request = Some(request);
        self.queued.asked_at = Some(Instant::now());
        self.queued.over.is_asked();
        let room_id = self.queued.room.clone();
        self.send_matrix(MatrixCmd::AskQueued { request, room_id });
    }

    /// The session of `user_id` has ended, and the login form says what its logout loses.
    pub(super) fn note_whose_login_ended(&mut self, user_id: &str) {
        self.queued.ended = Some(user_id.to_owned());
    }

    /// The account whose session waits for a login again, while its form is there.
    pub(super) fn whose_login_ended(&self) -> Option<&str> {
        let ended = self.queued.ended.as_deref();
        ended.filter(|_| self.user_id.is_none())
    }

    /// Without a request it is of the session that waits for a login again.
    pub(super) fn on_queued(&mut self, request: Option<u64>, queued: Queued, drafts: Vec<Scope>) {
        if request.is_none() {
            self.queued.room = None;
            self.queued.over.forget();
        }
        if request.is_none() || request == self.queued.request {
            self.queued.said = queued;
            self.queued.drafts = drafts.into_iter().collect();
            self.queued.over.is_answered();
            self.queued.request = None;
        }
    }

    /// The rooms that the question which stands is about, if it says what is lost there.
    fn rooms_in_question(&self) -> Option<Rooms> {
        match self.question() {
            Some(About::Logout) => Some(Rooms::All),
            Some(About::Row(Confirm::Leave)) => self.rooms_to_leave(),
            _ => None,
        }
    }

    pub(super) fn queued_tick(&mut self) {
        let Some(rooms) = self.rooms_in_question() else {
            return;
        };
        if self.queued.of(&rooms).is_none() {
            // (An invitation was accepted while its Room info was open.)
            return self.ask_queued_anew(rooms.asked());
        }
        let pause = match self.queued.request {
            Some(_) => UNANSWERED,
            // Nobody knows how much waits until it has looked again.
            None if self.queued.over.is_new_in(&rooms) => Duration::ZERO,
            None => AGAIN,
        };
        let long_ago = |at: Instant| at.elapsed() >= pause;
        if self.queued.asked_at.is_none_or(long_ago) {
            self.ask_queued();
        }
    }

    /// What is not sent in `rooms`.
    fn not_sent_in(&self, rooms: &Rooms) -> Waits {
        let boxes = self.attach.pending.iter();
        let boxes = boxes.filter(|((room, _), _)| rooms.has(room));
        let waiting = || boxes.clone().flat_map(|(_, files)| files);
        let recorded = waiting().filter(|file| self.attach.voice(file).is_some());
        let recorded = recorded.count();
        // (Of the files that are only being read nobody knows yet for which room they are.)
        let (records, read) = match rooms {
            Rooms::All => (self.recording().is_some(), self.reading_files()),
            Rooms::These(rooms) => (rooms.iter().any(|room| self.recording_in(room)), 0),
        };
        let (voice, files) = self.files_on_their_way(rooms);
        Waits {
            messages: self.unsent_in(rooms),
            voice: recorded + usize::from(records) + voice,
            files: waiting().count() - recorded + read + files,
            drafts: self.drafts_unsent(rooms),
        }
    }

    /// In how many of these `rooms` and of their threads something is written and not sent: what the
    /// app has there counts, and elsewhere what the worker said. So a draft that is only being
    /// stored is no news to anybody who reads the question.
    fn drafts_unsent(&self, rooms: &Rooms) -> usize {
        if self.is_demo() {
            return 0;
        }
        let here = self.drafts_here(self.whose_login_ended());
        let here = here.iter().filter(|((room, _), _)| rooms.has(room));
        let said = self.queued.of(rooms).into_iter();
        let mut all: HashSet<&Scope> = said.flat_map(|said| &said.drafts).collect();
        for (scope, is_one) in here {
            match is_one {
                true => all.insert(scope),
                false => all.remove(scope),
            };
        }
        // (That one has no room yet.)
        let begun = matches!(rooms, Rooms::All) && self.begun_chat_waits();
        all.len() + usize::from(begun)
    }

    /// What waits to be sent, changes to messages with it: as the worker said, and what the app
    /// knows since. (Not the files that are not in the send queue.)
    #[cfg(test)]
    pub(super) fn unsent(&self) -> Queued {
        self.unsent_in(&Rooms::All)
    }

    /// The messages that wait to be sent in `rooms`, and changes to them: as the worker said, and
    /// what the app knows since. A file is one of them once it is in the send queue.
    fn unsent_in(&self, rooms: &Rooms) -> Queued {
        let waiting = |messages: &[Message]| {
            let mut all = messages.iter();
            // (The stand-in of a file is none: that is counted as a file, or is in the queue.)
            all.any(|one| {
                one.local.is_none() && (one.state == SendState::Sending || one.failed_any())
            })
        };
        let open = self.open_room_id();
        let mut asked = self.rooms.iter().filter(|room| rooms.has(&room.id));
        let is_open = |room: &Room| Some(room.id.as_str()) == open;
        // A room whose thread is open keeps its own messages beside the thread's.
        let in_room = self.threads.open.as_ref();
        let in_room = in_room.filter(|_| open.is_some_and(|open| rooms.has(open)));
        let here = in_room.is_some_and(|view| waiting(view.room_messages()))
            || asked
                .clone()
                .any(|room| is_open(room) && waiting(&room.messages));
        let said = match self.is_demo() {
            true => Queued::Nothing,
            false => self
                .queued
                .of(rooms)
                .map(|said| said.said)
                .unwrap_or_default(),
        };
        match said {
            // Not in the queue yet, and in no number. (Nor a change that comes back into the
            // message box.)
            _ if self.texts_on_their_way(rooms) => Queued::Something(0),
            // In the queue since the worker looked.
            _ if self.queued.over.any_in(rooms) => Queued::Something(0),
            Queued::Something(_) => said,
            _ if here => Queued::Something(0),
            // Of a room that is not open the app has what it saw there last.
            Queued::Unknown if asked.any(|room| waiting(&room.messages)) => Queued::Something(0),
            Queued::Unknown | Queued::Nothing => said,
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::matrix::{
        BackupStatus, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RecoveryStatus, Security,
    };
    use crate::modal::LoginForm;
    use crate::time::given::GivenClock;

    /// An app with an account whose keys are backed up, in which everything it knows of is sent.
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::demo();
        app.is_demo = false;
        app.matrix = Some(handle);
        app.user_id = Some("@alice:example.org".to_owned());
        app.on_matrix(MatrixEvent::Security(Security {
            backup: BackupStatus::Enabled,
            recovery: RecoveryStatus::Ready,
            ..Security::default()
        }));
        (app, commands)
    }

    /// The numbers the worker was asked with since the last time.
    fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<u64> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::AskQueued { request, .. } => Some(request),
                _ => None,
            })
            .collect()
    }

    fn answer(app: &mut App, request: u64, queued: Queued) {
        let request = Some(request);
        app.on_matrix(MatrixEvent::Queued {
            request,
            queued,
            drafts: Vec::new(),
        });
    }

    fn warns(app: &App) -> bool {
        let losses = app.logout_losses();
        losses.is_some_and(|losses| losses.contains("not sent yet"))
    }

    fn may_warn(app: &App) -> bool {
        let losses = app.logout_losses();
        losses.is_some_and(|losses| losses.contains("may not be sent yet"))
    }

    /// The app has nothing of a room it has not opened since the start. The settings ask when
    /// they open, so that the answer is there before "Log out" is pressed.
    #[test]
    fn a_logout_says_that_something_waits_in_a_room_nobody_opened() {
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked once");
        };
        // (Nobody knows yet: that nothing is lost would be a guess.)
        assert!(may_warn(&app));
        answer(&mut app, request, Queued::Nothing);
        assert_eq!(app.logout_losses(), None);
        app.modal = None;
        app.perform(Action::OpenSettings);
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked anew");
        };
        answer(&mut app, request, Queued::Something(1));
        assert!(warns(&app));
    }

    /// Nothing waited when the settings were open last. A message has got stuck since, in a room
    /// that is not open any more: before the new answer is there nobody says that nothing is lost.
    #[test]
    fn what_was_said_at_the_settings_last_time_does_not_hold_the_next_time() {
        let (mut app, mut commands) = connected();
        let mut opens = |app: &mut App| {
            app.modal = None;
            app.perform(Action::OpenSettings);
            asked(&mut commands)[0]
        };
        let request = opens(&mut app);
        answer(&mut app, request, Queued::Nothing);
        assert_eq!(app.logout_losses(), None);
        // As "Log out" is pressed, or stands, it is asked again, and nothing flickers.
        app.ask_queued();
        assert_eq!(app.logout_losses(), None);

        opens(&mut app);
        assert!(may_warn(&app));
        let other = (0..app.rooms.len()).find(|room| *room != app.active);
        app.rooms[other.unwrap()].messages.push(Message {
            state: SendState::Sending,
            ..Message::default()
        });
        let request = opens(&mut app);
        assert!(warns(&app));
        answer(&mut app, request, Queued::Nothing);
        assert_eq!(app.logout_losses(), None);
    }

    /// In full and in short, at the settings and at the login.
    #[test]
    fn a_logout_says_how_many_messages_it_drops_or_that_nobody_knows() {
        let (mut app, _commands) = connected();
        let request = None;
        for (queued, long, short) in [
            (
                Queued::Unknown,
                "Some messages may not be sent yet: logging out drops them.",
                "maybe unsent messages",
            ),
            (
                Queued::Something(0),
                "Some messages are not sent yet: logging out drops them.",
                "unsent messages",
            ),
            (
                Queued::Something(1),
                "1 message is not sent yet: logging out drops it.",
                "1 unsent message",
            ),
            (
                Queued::Something(12),
                "12 messages are not sent yet: logging out drops them.",
                "12 unsent messages",
            ),
        ] {
            app.on_matrix(MatrixEvent::Queued {
                request,
                queued,
                drafts: Vec::new(),
            });
            assert_eq!(app.logout_losses().as_deref(), Some(long));
            let lost = app.logout_losses_in_short();
            assert_eq!(lost.unwrap(), format!("Lost: {short}"));
            assert_eq!(app.losses_at_login().as_deref(), Some(long));
            let offer = app.logout_offer_in_short();
            assert!(offer.ends_with(&format!(", {short}")), "{offer}");
        }
        // Without key backup it is one sentence with that.
        app.on_matrix(MatrixEvent::Security(Security {
            backup: BackupStatus::Inactive,
            ..Security::default()
        }));
        let queued = Queued::Something(1);
        app.on_matrix(MatrixEvent::Queued {
            request,
            queued,
            drafts: Vec::new(),
        });
        assert_eq!(
            app.logout_losses().as_deref(),
            Some(
                "1 message is not sent yet, and key backup is not on: logging out drops it, and \
                 encrypted messages read here may not open again."
            )
        );
    }

    fn hears(app: &mut App, queued: Queued, drafts: Vec<Scope>) {
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued,
            drafts,
        });
    }

    /// `n` drafts of which the app has seen nothing.
    fn elsewhere(n: usize) -> Vec<Scope> {
        let root = |n: usize| (n % 2 == 1).then(|| format!("$root{n}"));
        (0..n).map(|n| ("!unseen:x".to_owned(), root(n))).collect()
    }

    /// The drafts in the store go with it. They are named beside what waits, in full and in
    /// short, at the settings and at the login.
    #[test]
    fn a_logout_says_how_many_drafts_it_drops() {
        let (mut app, _commands) = connected();
        for (queued, drafts, long, short) in [
            (
                Queued::Nothing,
                1,
                "1 draft is not sent yet: logging out drops it.",
                "1 draft",
            ),
            (
                Queued::Nothing,
                2,
                "2 drafts are not sent yet: logging out drops them.",
                "2 drafts",
            ),
            (
                Queued::Something(1),
                1,
                "1 message and 1 draft are not sent yet: logging out drops them.",
                "1 unsent, 1 draft",
            ),
            (
                Queued::Something(3),
                2,
                "3 messages and 2 drafts are not sent yet: logging out drops them.",
                "3 unsent, 2 drafts",
            ),
            (
                Queued::Something(0),
                2,
                "Some messages and 2 drafts are not sent yet: logging out drops them.",
                "some unsent, 2 drafts",
            ),
            (
                Queued::Unknown,
                2,
                "2 drafts and maybe some messages are not sent yet: logging out drops them.",
                "2 drafts, maybe more",
            ),
        ] {
            hears(&mut app, queued, elsewhere(drafts));
            assert_eq!(app.logout_losses().as_deref(), Some(long));
            let lost = app.logout_losses_in_short();
            assert_eq!(lost.unwrap(), format!("Lost: {short}"));
            assert_eq!(app.losses_at_login().as_deref(), Some(long));
            let offer = app.logout_offer_in_short();
            assert!(offer.ends_with(&format!(", {short}")), "{offer}");
        }
        app.on_matrix(MatrixEvent::Security(Security {
            backup: BackupStatus::Inactive,
            ..Security::default()
        }));
        hears(&mut app, Queued::Nothing, elsewhere(2));
        assert_eq!(
            app.logout_losses().as_deref(),
            Some(
                "2 drafts are not sent yet, and key backup is not on: logging out drops them, \
                 and encrypted messages read here may not open again."
            )
        );
        // What was said when the settings were open last does not hold.
        app.perform(Action::OpenSettings);
        assert!(may_warn(&app) && !app.logout_losses().unwrap().contains("draft"));
        // The demo stores none.
        hears(&mut app, Queued::Nothing, elsewhere(2));
        (app.is_demo, app.matrix) = (true, None);
        assert!(!app.logout_losses().unwrap_or_default().contains("draft"));
    }

    /// Where the app has seen the draft, or has one, what it has now counts: the store hears
    /// of that a moment later, which is no other number. Of the other rooms and threads the
    /// store knows, and of one whose draft is still on its way to the app.
    #[test]
    fn a_draft_counts_once_and_as_it_is_in_the_app() {
        let (mut app, _commands) = connected();
        let open = (app.open_room_id().unwrap().to_owned(), None);
        let says = |app: &mut App, stored: &[&Scope]| {
            let mut drafts = elsewhere(1);
            drafts.extend(stored.iter().map(|scope| (*scope).clone()));
            hears(app, Queued::Nothing, drafts);
            app.drafts_unsent(&Rooms::All)
        };
        assert_eq!(says(&mut app, &[]), 1);
        assert_eq!(says(&mut app, &[&open]), 2, "it is on its way");
        app.on_matrix(MatrixEvent::Draft {
            room_id: open.0.clone(),
            thread: None,
            text: "begun".to_owned(),
        });
        for stored in [vec![], vec![&open]] {
            assert_eq!(says(&mut app, &stored), 2);
        }
        // It is deleted.
        app.composer.set_text("");
        for stored in [vec![&open], vec![]] {
            assert_eq!(says(&mut app, &stored), 1);
        }
        // A thread there, with a text in both.
        app.composer.set_text("another");
        app.rooms[app.active].messages[0].item =
            Some(crate::model::ItemRef::Event("$root:x".to_owned()));
        app.open_thread(0);
        assert!(app.thread_open());
        app.composer.set_text("an answer");
        let thread = (open.0.clone(), Some("$root:x".to_owned()));
        for stored in [vec![], vec![&open], vec![&open, &thread]] {
            assert_eq!(says(&mut app, &stored), 3);
        }
        // Another room is opened: the two stay where they are.
        let other = (0..app.rooms.len()).find(|room| *room != app.active);
        app.perform(Action::OpenRoom(other.unwrap()));
        for stored in [vec![], vec![&open], vec![&open, &thread]] {
            assert_eq!(says(&mut app, &stored), 3);
        }
    }

    /// The store keeps a text that is with the worker as the draft of its conversation until the
    /// send queue has it. It counts as a message, and not as a draft beside that, also where the
    /// app was not told yet what the store had there before.
    #[test]
    fn a_text_that_is_on_its_way_is_not_counted_as_a_draft_too() {
        use crate::app::drafts::Hand;
        for hand in [Hand::Text(1), Hand::Files(1), Hand::Big(1)] {
            let (mut app, _commands) = connected();
            let open = (app.open_room_id().unwrap().to_owned(), None);
            let mut stored = elsewhere(1);
            stored.push(open.clone());
            app.hand_draft(hand, open.clone(), "on its way".to_owned());
            hears(&mut app, Queued::Nothing, stored);
            assert_eq!(app.drafts_unsent(&Rooms::All), 1, "{hand:?}");
            // The same of that room alone, before it is left.
            let left = Rooms::These(vec![open.0.clone()]);
            app.ask_queued_anew(left.asked());
            app.on_matrix(MatrixEvent::Queued {
                request: app.queued_request(),
                queued: Queued::Nothing,
                drafts: vec![open.clone()],
            });
            assert!(
                app.queued
                    .of(&left)
                    .is_some_and(|said| !said.drafts.is_empty())
            );
            assert_eq!(app.drafts_unsent(&left), 0, "{hand:?}");
            // What is written there since is one.
            app.composer.set_text("and this");
            assert_eq!(app.drafts_unsent(&left), 1, "{hand:?}");
        }
    }

    /// At the login screen as well: what was begun or deleted just as the session ended is
    /// counted so, whatever its store has heard of that.
    #[test]
    fn the_logout_of_the_login_form_counts_the_drafts_as_they_were_last() {
        let (mut app, _commands) = connected();
        let ids: Vec<String> = app.rooms.iter().map(|room| room.id.clone()).collect();
        let is_told = |app: &mut App, room: usize, text: &str| {
            app.perform(Action::OpenRoom(room));
            app.on_matrix(MatrixEvent::Draft {
                room_id: ids[room].clone(),
                thread: None,
                text: text.to_owned(),
            });
        };
        is_told(&mut app, 0, "deleted in a moment");
        app.composer.set_text("");
        is_told(&mut app, 1, "");
        app.composer.set_text("begun just now");
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://matrix.example.org".to_owned(),
                user_id: "@alice:example.org".to_owned(),
                device_id: "DEVICE".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "Log in again.".to_owned(),
        });
        let mut stored = elsewhere(1);
        stored.push((ids[0].clone(), None));
        hears(&mut app, Queued::Nothing, stored);
        let offer = app.logout_offer();
        assert!(offer.contains("2 drafts are not sent yet"), "{offer}");
        assert!(app.logout_offer_in_short().ends_with(", 2 drafts"));
    }

    /// The store cannot be read: the user hears of messages that may be lost.
    #[test]
    fn where_nobody_knows_it_does_not_say_that_nothing_is_lost() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        let request = asked(&mut commands)[0];
        answer(&mut app, request, Queued::Unknown);
        assert!(may_warn(&app));
        // The demo has no worker, and sends nothing.
        (app.is_demo, app.matrix) = (true, None);
        assert_eq!(app.logout_losses(), None);
    }

    #[test]
    fn only_the_answer_to_the_last_question_counts() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        app.ask_queued();
        let [first, second] = asked(&mut commands)[..] else {
            panic!("not asked twice");
        };
        answer(&mut app, second, Queued::Something(2));
        answer(&mut app, first, Queued::Nothing);
        assert!(warns(&app));
        app.reset_session();
        answer(&mut app, second, Queued::Nothing);
        assert_eq!(app.queued, Seen::default());
    }

    /// What is in the open room the app sees itself, before any answer. A room that is not open
    /// shows what it showed last, which may be sent by now.
    #[test]
    fn a_message_counts_while_it_is_on_its_way_and_no_longer() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: Queued::Nothing,
            drafts: Vec::new(),
        });
        let open = app.active;
        app.rooms[open].messages[0].state = SendState::Sending;
        assert!(warns(&app));
        app.rooms[open].messages[0].state = SendState::Sent;
        let other = (0..app.rooms.len()).find(|room| *room != open).unwrap();
        app.rooms[other].messages.push(Message {
            state: SendState::Sending,
            ..Message::default()
        });
        assert_eq!(app.logout_losses(), None);
    }

    /// The user reads the question while the connection comes back and everything goes out. A
    /// worker that starts its session anew answers nothing: it is asked again later.
    #[test]
    fn while_the_question_stands_the_worker_is_asked_again() {
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        let first = asked(&mut commands);
        answer(&mut app, first[0], Queued::Something(1));
        clock.pass(AGAIN);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 0, "nobody is at \"Log out\"");

        app.set_window_asks(Some(About::Logout));
        app.on_tick();
        let [request] = asked(&mut commands)[..] else {
            panic!("not asked again");
        };
        clock.pass(AGAIN);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 0, "the answer is still to come");
        answer(&mut app, request, Queued::Nothing);
        assert!(!warns(&app));
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 1);
        clock.pass(UNANSWERED);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 1, "that one got no answer");
    }

    /// Not only when the answer that does not come is late.
    #[test]
    fn a_worker_with_a_new_session_is_asked_at_once_while_the_question_stands() {
        let _clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        app.set_window_asks(Some(About::Logout));
        assert_eq!(asked(&mut commands).len(), 1);
        app.on_matrix(MatrixEvent::SessionRestarting);
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 0, "it would refuse");
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".to_owned(),
        });
        app.on_tick();
        assert_eq!(asked(&mut commands).len(), 1);
    }

    /// The login form of a session that waits for a login again has "Log out", too. Of an
    /// answer that is still on its way from the session before it takes nothing.
    #[test]
    fn the_logout_of_the_login_form_says_that_something_waits() {
        let (mut app, mut commands) = connected();
        app.ask_queued();
        let late = asked(&mut commands)[0];
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://matrix.example.org".to_owned(),
                user_id: "@me:example.org".to_owned(),
                device_id: "DEVICE".to_owned(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "Log in again.".to_owned(),
        });
        answer(&mut app, late, Queued::Nothing);
        assert!(app.logout_offer().contains("may not be sent yet"));
        let request = None;
        for (queued, says) in [
            (Queued::Something(2), "2 messages are not sent yet"),
            (Queued::Unknown, "may not be sent yet"),
        ] {
            app.on_matrix(MatrixEvent::Queued {
                request,
                queued,
                drafts: Vec::new(),
            });
            assert!(app.logout_offer().contains(says), "{queued:?}");
        }
        let queued = Queued::Nothing;
        app.on_matrix(MatrixEvent::Queued {
            request,
            queued,
            drafts: Vec::new(),
        });
        assert_eq!(app.logout_offer(), LoginForm::LOGOUT_OFFER);
    }
}
